//! Native control transfers preserve MediaTek's reserved bmRequestType recipient bits.
//! nusb selects the physical device and reads its active USB configuration.
use crate::{
    Result, error,
    usb::{Io, Out, Pipes, select},
};
use nusb::MaybeFuture;
use radio_phy::PhyError;
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Usb::*},
        Foundation::{ERROR_DEVICE_NOT_CONNECTED, ERROR_IO_PENDING},
        Storage::FileSystem::FILE_FLAG_OVERLAPPED,
        System::{IO::{OVERLAPPED, CancelIoEx, GetOverlappedResult}, Threading::{CreateEventW, WaitForSingleObject}},
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    },
    core::GUID,
};

fn last() -> PhyError {
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(ERROR_DEVICE_NOT_CONNECTED as i32) {
        PhyError::NotReady
    } else {
        error(e)
    }
}

/// Preserve disconnect detection while naming the WinUSB operation that failed.
fn context(what: String) -> PhyError {
    match last() {
        PhyError::NotReady => PhyError::NotReady,
        e => error(format!("{what}: {e}")),
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn instance(info: &nusb::DeviceInfo, number: u8) -> Result<Vec<u16>> {
    let parent = wide(info.instance_id());
    if info
        .driver()
        .is_some_and(|d| d.eq_ignore_ascii_case("winusb"))
    {
        return Ok(parent);
    }
    let mut node = 0;
    let mut child = 0;
    // All CM output buffers live until their synchronous call returns.
    unsafe {
        if CM_Locate_DevNodeW(&mut node, parent.as_ptr(), 0) != CR_SUCCESS
            || CM_Get_Child(&mut child, node, 0) != CR_SUCCESS
        {
            return Err(error("cannot locate WLAN child of the selected USB device"));
        }
        let mi = format!("&mi_{number:02x}");
        loop {
            let mut id = vec![0u16; MAX_DEVICE_ID_LEN as usize];
            if CM_Get_Device_IDW(child, id.as_mut_ptr(), id.len() as u32, 0) == CR_SUCCESS {
                let value = String::from_utf16_lossy(&id).to_ascii_lowercase();
                if value.split('\\').nth(1).is_some_and(|p| p.ends_with(&mi)) {
                    return Ok(id);
                }
            }
            let prev = child;
            if CM_Get_Sibling(&mut child, prev, 0) != CR_SUCCESS {
                break;
            }
        }
    }
    Err(error(
        "selected WLAN function has no matching Windows device instance",
    ))
}

struct Handle {
    raw: WINUSB_INTERFACE_HANDLE,
    parent: WINUSB_INTERFACE_HANDLE,
    file: File,
}
// WinUSB permits concurrent transfers to different pipes. Arc owns the file and the
// interface until all reader threads finish. No raw handle escapes this module.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinUsb_Free(self.raw);
            if !self.parent.is_null() {
                WinUsb_Free(self.parent);
            }
        }
    }
}

impl Handle {
    fn from_path(path: &OsStr, selected: &Pipes) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(path)
            .map_err(error)?;
        let mut raw = null_mut();
        if unsafe { WinUsb_Initialize(file.as_raw_handle(), &mut raw) } == 0 {
            return Err(last());
        }
        let mut h = Self {
            raw,
            parent: null_mut(),
            file,
        };
        if h.matches(selected) {
            return Ok(h);
        }
        // A whole-device WinUSB binding exposes subsequent interfaces as associated handles.
        for i in 0..=u8::MAX {
            let mut associated = null_mut();
            if unsafe { WinUsb_GetAssociatedInterface(raw, i, &mut associated) } == 0 {
                break;
            }
            h.raw = associated;
            if h.matches(selected) {
                h.parent = raw;
                return Ok(h);
            }
            h.raw = raw;
            unsafe {
                WinUsb_Free(associated);
            }
        }
        Err(error("WinUSB has no matching active WLAN interface"))
    }

    fn matches(&self, selected: &Pipes) -> bool {
        let mut desc = USB_INTERFACE_DESCRIPTOR::default();
        if unsafe { WinUsb_QueryInterfaceSettings(self.raw, 0, &mut desc) } == 0
            || desc.bInterfaceNumber != selected.number
            || desc.bInterfaceClass != 255
        {
            return false;
        }
        let mut eps = Vec::new();
        for i in 0..desc.bNumEndpoints {
            let mut p = WINUSB_PIPE_INFORMATION::default();
            if unsafe { WinUsb_QueryPipe(self.raw, 0, i, &mut p) } == 0 {
                return false;
            }
            if p.PipeType == UsbdPipeTypeBulk {
                eps.push(p.PipeId);
            }
        }
        eps.iter()
            .copied()
            .filter(|p| p & 128 != 0)
            .eq(selected.input.iter().copied())
            && eps
                .iter()
                .copied()
                .filter(|p| p & 128 == 0)
                .take(2)
                .eq([selected.command, selected.data])
    }

    fn open(id: &[u16], selected: &Pipes) -> Result<Self> {
        // Zadig/WinUSB INF files can register different interface GUIDs. Ask CM for
        // present symbolic links of this exact devnode, never a VID/PID wildcard.
        let mut idx = 0;
        let mut failure = error("no WinUSB device path for selected WLAN function");
        loop {
            let mut guid = GUID::default();
            let ret =
                unsafe { CM_Enumerate_Classes(idx, &mut guid, CM_ENUMERATE_CLASSES_INTERFACE) };
            if ret == CR_NO_SUCH_VALUE {
                break;
            }
            if ret != CR_SUCCESS {
                return Err(error(format!("CM_Enumerate_Classes returned {ret}")));
            }
            idx += 1;
            let mut len = 0;
            if unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &guid, id.as_ptr(), 0) }
                != CR_SUCCESS
                || len <= 1
            {
                continue;
            }
            let mut paths = vec![0u16; len as usize];
            if unsafe {
                CM_Get_Device_Interface_ListW(&guid, id.as_ptr(), paths.as_mut_ptr(), len, 0)
            } != CR_SUCCESS
            {
                continue;
            }
            for path in paths.split(|&c| c == 0).take_while(|p| !p.is_empty()) {
                match Self::from_path(&OsString::from_wide(path), selected) {
                    Ok(h) => return Ok(h),
                    Err(e) => failure = e,
                }
            }
        }
        Err(failure)
    }

    fn timeout(&self, pipe: u8, ms: u32) -> Result<()> {
        if unsafe {
            WinUsb_SetPipePolicy(
                self.raw,
                pipe,
                PIPE_TRANSFER_TIMEOUT,
                4,
                (&ms as *const u32).cast(),
            )
        } == 0
        {
            return Err(context(format!("set timeout on pipe {pipe:#04x}")));
        }
        Ok(())
    }
}

const RX_DEPTH: usize = 32;
const RX_SIZE: usize = 65536;

struct ReadSlot<'a> {
    handle: &'a Handle,
    ep: u8,
    event: OwnedHandle,
    request: Box<OVERLAPPED>,
    buffer: Vec<u8>,
    pending: bool,
}

impl<'a> ReadSlot<'a> {
    fn new(handle: &'a Handle, ep: u8) -> Result<Self> {
        let event = unsafe { CreateEventW(null_mut(), 1, 0, null_mut()) };
        if event.is_null() {
            return Err(last());
        }
        Ok(Self {
            handle,
            ep,
            event: unsafe { OwnedHandle::from_raw_handle(event) },
            request: Box::default(),
            buffer: vec![0; RX_SIZE],
            pending: false,
        })
    }

    fn submit(&mut self) -> Result<()> {
        *self.request = OVERLAPPED {
            hEvent: self.event.as_raw_handle(),
            ..Default::default()
        };
        let ok = unsafe {
            WinUsb_ReadPipe(
                self.handle.raw,
                self.ep,
                self.buffer.as_mut_ptr(),
                RX_SIZE as u32,
                null_mut(),
                &raw mut *self.request,
            )
        };
        if ok == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(last());
        }
        self.pending = true;
        Ok(())
    }

    fn complete(&mut self) -> Result<Option<usize>> {
        match unsafe { WaitForSingleObject(self.event.as_raw_handle(), 25) } {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => (),
            _ => return Err(last()),
        }
        let mut n = 0;
        let ok = unsafe {
            GetOverlappedResult(self.handle.file.as_raw_handle(), &raw const *self.request, &mut n, 0)
        };
        if ok == 0 {
            return Err(last());
        }
        self.pending = false;
        Ok(Some(n as usize))
    }
}

impl Drop for ReadSlot<'_> {
    fn drop(&mut self) {
        if self.pending {
            // Cancellation is asynchronous. Keep the buffer, event and request alive until completion.
            let file = self.handle.file.as_raw_handle();
            unsafe {
                CancelIoEx(file, &raw const *self.request);
                GetOverlappedResult(file, &raw const *self.request, &mut 0, 1);
            }
        }
    }
}

fn read_pipe(
    handle: &Handle,
    ep: u8,
    depth: usize,
    stop: &AtomicBool,
    tx: &mpsc::SyncSender<Packet>,
    ready: &mpsc::Sender<Result<()>>,
) -> Result<()> {
    let mut slots = (0..depth)
        .map(|_| ReadSlot::new(handle, ep))
        .collect::<Result<Vec<_>>>()?;
    for slot in &mut slots {
        slot.submit()?;
    }
    if ready.send(Ok(())).is_err() {
        return Ok(());
    }
    // Consume in submission order even if the worker wakes after multiple completions.
    let mut index = 0;
    loop {
        let slot = &mut slots[index];
        index = (index + 1) % depth;
        if stop.load(Ordering::Acquire) {
            break;
        }
        let n = loop {
            if let Some(n) = slot.complete()? {
                break n;
            }
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
        };
        let packet = (n != 0).then(|| (Instant::now(), slot.buffer[..n].to_vec()));
        slot.submit()?;
        if let Some(packet) = packet && tx.send(Ok(packet)).is_err() {
            break;
        }
    }
    Ok(())
}

type Packet = Result<(Instant, Vec<u8>)>;
pub(crate) struct WinUsb {
    handle: Arc<Handle>,
    pipes: Pipes,
    stop: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
    powered: bool,
    rx: Option<Receiver<Packet>>,
}
impl WinUsb {
    pub fn open(info: nusb::DeviceInfo, preferred: Option<u8>) -> Result<Self> {
        let dev = info.open().wait().map_err(error)?;
        let pipes = select(dev.active_configuration().map_err(error)?, preferred)?;
        let handle = Arc::new(Handle::open(&instance(&info, pipes.number)?, &pipes)?);
        handle.timeout(0, 1000)?;
        handle.timeout(pipes.command, 1000)?;
        handle.timeout(pipes.data, 1000)?;
        for &ep in &pipes.input {
            // RAW_IO bypasses WinUSB's per-pipe software serialization.
            let enabled = 1u8;
            if unsafe {
                WinUsb_SetPipePolicy(handle.raw, ep, RAW_IO, 1, (&enabled as *const u8).cast())
            } == 0
            {
                return Err(context(format!("enable RAW_IO on pipe {ep:#04x}")));
            }
            handle.timeout(ep, 0)?;
        }
        Ok(Self {
            handle,
            pipes,
            stop: Arc::default(),
            readers: vec![],
            powered: false,
            rx: None,
        })
    }
}
impl Drop for WinUsb {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.rx.take();
        // Workers cancel and drain their own requests. A stalled driver keeps its worker
        // and handle alive without blocking the caller or freeing kernel-owned memory.
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.readers.iter().any(|r| !r.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if self.powered && self.readers.iter().all(|r| r.is_finished()) {
            let _ = crate::regs::wfsys_reset(self);
        }
    }
}

impl Io for WinUsb {
    fn control(
        &mut self,
        kind: u8,
        request: u8,
        value: u16,
        index: u16,
        b: &mut [u8],
    ) -> Result<()> {
        let length = u16::try_from(b.len()).map_err(error)?;
        let setup = WINUSB_SETUP_PACKET {
            RequestType: kind,
            Request: request,
            Value: value,
            Index: index,
            Length: length,
        };
        let mut n = 0;
        let ptr = if b.is_empty() {
            null_mut()
        } else {
            b.as_mut_ptr()
        };
        if unsafe {
            WinUsb_ControlTransfer(
                self.handle.raw,
                setup,
                ptr,
                length.into(),
                &mut n,
                null_mut(),
            )
        } == 0
        {
            return Err(context(format!(
                "control {kind:#04x}/{request:#04x} value {value:#06x} index {index:#06x}"
            )));
        }
        if (kind, request) == (0x5f, 4) {
            self.powered = true;
        }
        if n != u32::from(length) {
            return Err(error("short WinUSB control transfer"));
        }
        Ok(())
    }
    fn send(&mut self, pipe: Out, b: &[u8]) -> Result<()> {
        let ep = match pipe {
            Out::Command => self.pipes.command,
            Out::Data => self.pipes.data,
        };
        let mut n = 0;
        if unsafe {
            WinUsb_WritePipe(
                self.handle.raw,
                ep,
                b.as_ptr(),
                b.len() as u32,
                &mut n,
                null_mut(),
            )
        } == 0
        {
            return Err(last());
        }
        if n as usize != b.len() {
            return Err(error("short WinUSB bulk OUT"));
        }
        Ok(())
    }
    fn start_rx(&mut self) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(128);
        self.rx = Some(rx);
        for (i, &ep) in self.pipes.input.iter().enumerate() {
            let (ready, started) = mpsc::channel();
            let depth = if i == 0 { RX_DEPTH } else { 1 };
            let (handle, stop, tx) = (self.handle.clone(), self.stop.clone(), tx.clone());
            self.readers.push(
                thread::Builder::new()
                    .name(format!("mt7921au-rx-{ep:02x}"))
                    .spawn(move || {
                        if let Err(e) = read_pipe(&handle, ep, depth, &stop, &tx, &ready) {
                            let _ = ready.send(Err(error(e.to_string())));
                            let _ = tx.send(Err(e));
                        }
                    })
                    .map_err(error)?,
            );
            started.recv_timeout(Duration::from_secs(2)).map_err(error)??;
        }
        Ok(())
    }
    fn receive(&mut self, wait: Duration) -> Result<Option<(Instant, Vec<u8>)>> {
        match self
            .rx
            .as_ref()
            .ok_or(PhyError::NotReady)?
            .recv_timeout(wait)
        {
            Ok(v) => v.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(PhyError::NotReady),
        }
    }
}

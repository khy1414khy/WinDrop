//! AirDrop 풍 알림음: 외부 오디오 파일 없이 16-bit mono 44.1 kHz PCM WAV를 메모리에서 합성.
//!
//! 합성 결과는 `OnceLock`에 캐시되어 `'static` 수명을 가지므로,
//! `PlaySoundW(SND_MEMORY | SND_ASYNC)`가 재생 도중 해제된 버퍼를 읽는 일이 없다.

use std::f64::consts::TAU;
#[cfg(any(windows, test))]
use std::sync::Mutex;
use std::sync::OnceLock;

/// 알림음 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundKind {
    /// 수신 요청: F5 → C6 상승 2음.
    Incoming,
    /// 전송 완료: G5 → B5 → D6 겹치는 차임 + 벨 꼬리.
    Complete,
    /// 오류: 280 Hz → 210 Hz 낮고 부드러운 톤.
    Error,
}

pub(crate) const SAMPLE_RATE: u32 = 44_100;
const BITS_PER_SAMPLE: u16 = 16;
const CHANNELS: u16 = 1;
/// 버퍼 끝 클릭 방지용 페이드아웃 길이(초).
const TAIL_FADE_S: f64 = 0.012;

/// 하나의 음(배음 포함). 주파수는 `f_start`에서 `f_end`로 지수 글라이드한다.
struct Tone {
    start_s: f64,
    dur_s: f64,
    f_start: f64,
    f_end: f64,
    amp: f64,
    /// (주파수 배수, 상대 이득)
    partials: &'static [(f64, f64)],
    attack_s: f64,
    /// 지수 감쇠 시상수(초).
    decay_tau_s: f64,
}

impl Tone {
    fn note(
        start_s: f64,
        dur_s: f64,
        freq: f64,
        amp: f64,
        partials: &'static [(f64, f64)],
        decay_tau_s: f64,
    ) -> Self {
        Self {
            start_s,
            dur_s,
            f_start: freq,
            f_end: freq,
            amp,
            partials,
            attack_s: 0.006,
            decay_tau_s,
        }
    }

    fn envelope(&self, t: f64) -> f64 {
        let attack = if t < self.attack_s {
            0.5 - 0.5 * (std::f64::consts::PI * t / self.attack_s).cos()
        } else {
            1.0
        };
        let decay = (-(t - self.attack_s).max(0.0) / self.decay_tau_s).exp();
        // 음 끝에서 0으로 수렴시켜 클릭 방지.
        let remain = self.dur_s - t;
        let release = if remain < TAIL_FADE_S {
            (remain / TAIL_FADE_S).max(0.0)
        } else {
            1.0
        };
        attack * decay * release
    }

    fn render_into(&self, buf: &mut [f64]) {
        let sr = f64::from(SAMPLE_RATE);
        let first = (self.start_s * sr).round() as usize;
        let count = (self.dur_s * sr).round() as usize;
        let ratio = self.f_end / self.f_start;
        let mut phases = [0.0f64; 4];
        debug_assert!(self.partials.len() <= phases.len());

        for i in 0..count {
            let Some(out) = buf.get_mut(first + i) else { break };
            let t = i as f64 / sr;
            let freq = self.f_start * ratio.powf(t / self.dur_s);
            let env = self.envelope(t);
            let mut s = 0.0;
            for (phase, &(mult, gain)) in phases.iter_mut().zip(self.partials) {
                s += gain * phase.sin();
                *phase = (*phase + TAU * freq * mult / sr) % TAU;
            }
            *out += self.amp * env * s;
        }
    }
}

/// 유리 같은 따뜻한 음색: 기음 + 부드러운 2배음.
const GLASS: &[(f64, f64)] = &[(1.0, 1.0), (2.0, 0.18), (3.0, 0.04)];
/// 벨 꼬리: 비정수배 부분음(2.76×)으로 금속성 잔향을 살짝 더한다.
const BELL: &[(f64, f64)] = &[(1.0, 1.0), (2.0, 0.22), (2.76, 0.08), (4.0, 0.03)];
/// 둔한 저음: 배음을 최소화.
const MUTED: &[(f64, f64)] = &[(1.0, 1.0), (2.0, 0.08)];

impl SoundKind {
    fn duration_s(self) -> f64 {
        match self {
            Self::Incoming => 0.350,
            Self::Complete => 0.450,
            Self::Error => 0.160,
        }
    }

    /// 정규화 후 최대 진폭(풀스케일 대비).
    fn peak(self) -> f64 {
        match self {
            Self::Incoming | Self::Complete => 0.55,
            Self::Error => 0.35,
        }
    }

    fn tones(self) -> Vec<Tone> {
        match self {
            Self::Incoming => vec![
                Tone::note(0.000, 0.240, 698.46, 0.9, GLASS, 0.075),
                Tone::note(0.105, 0.245, 1046.50, 1.0, GLASS, 0.095),
            ],
            Self::Complete => vec![
                Tone::note(0.000, 0.260, 783.99, 0.80, BELL, 0.080),
                Tone::note(0.070, 0.300, 987.77, 0.85, BELL, 0.090),
                Tone::note(0.140, 0.310, 1174.66, 1.00, BELL, 0.130),
            ],
            Self::Error => vec![Tone {
                start_s: 0.0,
                dur_s: 0.160,
                f_start: 280.0,
                f_end: 210.0,
                amp: 1.0,
                partials: MUTED,
                attack_s: 0.010,
                decay_tau_s: 0.070,
            }],
        }
    }

    /// PCM 샘플 합성(정규화 + 끝 페이드아웃).
    fn synthesize(self) -> Vec<i16> {
        let len = (self.duration_s() * f64::from(SAMPLE_RATE)).round() as usize;
        let mut mix = vec![0.0f64; len];
        for tone in self.tones() {
            tone.render_into(&mut mix);
        }

        let fade_len = (TAIL_FADE_S * f64::from(SAMPLE_RATE)) as usize;
        for (i, s) in mix.iter_mut().rev().take(fade_len).enumerate() {
            *s *= i as f64 / fade_len as f64;
        }

        let max = mix.iter().fold(0.0f64, |m, s| m.max(s.abs()));
        let gain = if max > 0.0 { self.peak() / max } else { 0.0 };
        mix.iter()
            .map(|s| (s * gain * f64::from(i16::MAX)).round().clamp(-32768.0, 32767.0) as i16)
            .collect()
    }

    /// 캐시된 WAV 바이트(RIFF 헤더 포함). 최초 호출 시 한 번만 합성한다.
    pub fn wav_bytes(self) -> &'static [u8] {
        static INCOMING: OnceLock<Vec<u8>> = OnceLock::new();
        static COMPLETE: OnceLock<Vec<u8>> = OnceLock::new();
        static ERROR: OnceLock<Vec<u8>> = OnceLock::new();
        let cell = match self {
            Self::Incoming => &INCOMING,
            Self::Complete => &COMPLETE,
            Self::Error => &ERROR,
        };
        cell.get_or_init(|| encode_wav(&self.synthesize()))
    }
}

/// 16-bit mono PCM 샘플을 표준 44바이트 헤더 WAV로 인코딩.
fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let block_align = CHANNELS * BITS_PER_SAMPLE / 8;
    let byte_rate = SAMPLE_RATE * u32::from(block_align);
    let data_len = (samples.len() * 2) as u32;

    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct PlaybackQueue {
    running: bool,
    next: Option<SoundKind>,
}

#[cfg(any(windows, test))]
fn enqueue(
    queue: &'static Mutex<PlaybackQueue>,
    kind: SoundKind,
    mut start: impl FnMut(SoundKind) -> bool + Send + 'static,
) {
    let mut pending = queue.lock().unwrap();
    pending.next = Some(kind);
    if pending.running {
        return;
    }

    pending.running = true;
    let worker = std::thread::Builder::new()
        .name("windrop-sound".into())
        .spawn(move || loop {
            let kind = {
                let mut pending = queue.lock().unwrap();
                let Some(kind) = pending.next.take() else {
                    pending.running = false;
                    return;
                };
                kind
            };
            // 장치가 없거나 재생이 실패해도 다음 알림에서 다시 시도한다.
            let _ = start(kind);
        });
    if worker.is_err() {
        *pending = PlaybackQueue::default();
    }
}

/// 알림음을 비동기로 재생한다. 재생 대기 중에는 마지막 요청만 보관한다.
#[cfg(windows)]
pub fn play(kind: SoundKind) {
    static QUEUE: Mutex<PlaybackQueue> = Mutex::new(PlaybackQueue { running: false, next: None });
    enqueue(&QUEUE, kind, start_playback);
}

#[cfg(windows)]
fn start_playback(kind: SoundKind) -> bool {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    use windows::core::PCWSTR;

    let wav = kind.wav_bytes();
    // SAFETY: `wav`는 OnceLock에 보관된 'static 버퍼이므로 SND_ASYNC 재생이 끝날 때까지 유효하다.
    // SND_MEMORY에서 첫 인자는 문자열이 아닌 메모리 WAV 이미지 포인터로 해석된다.
    unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
        .as_bool()
    }
}

/// 비 Windows 환경에서는 아무것도 하지 않는다.
#[cfg(not(windows))]
pub fn play(_kind: SoundKind) {}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [SoundKind; 3] = [SoundKind::Incoming, SoundKind::Complete, SoundKind::Error];

    #[test]
    fn busy_sound_worker_keeps_latest_request_and_recovers_from_failed_playback() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::thread;
        use std::time::Duration;

        static QUEUE: Mutex<PlaybackQueue> = Mutex::new(PlaybackQueue { running: false, next: None });
        let timeout = Duration::from_secs(5);
        let caller = thread::current().id();
        let (started, sounds) = channel();
        let (release, blocked) = channel();
        enqueue(&QUEUE, SoundKind::Incoming, move |kind| {
            started.send((kind, thread::current().id())).unwrap();
            if kind == SoundKind::Incoming {
                blocked.recv_timeout(timeout).unwrap();
                return false;
            }
            true
        });
        let (kind, worker) = sounds.recv_timeout(timeout).unwrap();
        assert_eq!(kind, SoundKind::Incoming);
        assert_ne!(worker, caller);
        for kind in [SoundKind::Complete, SoundKind::Error] {
            enqueue(&QUEUE, kind, |_| panic!("started a second worker"));
        }
        release.send(()).unwrap();
        assert_eq!(sounds.recv_timeout(timeout).unwrap(), (SoundKind::Error, worker));
        assert_eq!(sounds.recv_timeout(timeout), Err(RecvTimeoutError::Disconnected));
        assert!(!QUEUE.lock().unwrap().running);

        let (started, sounds) = channel();
        enqueue(&QUEUE, SoundKind::Complete, move |kind| started.send(kind).is_ok());
        assert_eq!(sounds.recv_timeout(timeout).unwrap(), SoundKind::Complete);
        assert_eq!(sounds.recv_timeout(timeout), Err(RecvTimeoutError::Disconnected));
    }

    fn u16_at(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([b[off], b[off + 1]])
    }

    fn u32_at(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    }

    #[test]
    fn wav_headers_are_valid() {
        for kind in ALL {
            let wav = kind.wav_bytes();
            assert!(wav.len() > 44, "{kind:?}");
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(u32_at(wav, 4) as usize, wav.len() - 8);
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(u32_at(wav, 16), 16);
            assert_eq!(u16_at(wav, 20), 1, "PCM");
            assert_eq!(u16_at(wav, 22), 1, "mono");
            assert_eq!(u32_at(wav, 24), 44_100);
            assert_eq!(u32_at(wav, 28), 88_200);
            assert_eq!(u16_at(wav, 32), 2);
            assert_eq!(u16_at(wav, 34), 16);
            assert_eq!(&wav[36..40], b"data");
            assert_eq!(u32_at(wav, 40) as usize, wav.len() - 44);
        }
    }

    #[test]
    fn pcm_samples_are_audible_and_unclipped() {
        for kind in ALL {
            let wav = kind.wav_bytes();
            let samples: Vec<i16> = wav[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect();
            let expected = (kind.duration_s() * 44_100.0).round() as usize;
            assert_eq!(samples.len(), expected, "{kind:?}");

            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak > 5_000, "{kind:?} too quiet: {peak}");
            assert!(peak < 32_000, "{kind:?} clipping: {peak}");
            // 시작/끝은 무음 근처여야 클릭이 없다.
            assert!(samples[0].unsigned_abs() < 500, "{kind:?} start click");
            assert_eq!(*samples.last().unwrap(), 0, "{kind:?} end click");
        }
    }

    #[test]
    fn cache_returns_same_buffer() {
        for kind in ALL {
            assert!(std::ptr::eq(kind.wav_bytes(), kind.wav_bytes()));
        }
    }
}

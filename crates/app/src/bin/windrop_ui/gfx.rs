//! GDI+ 얇은 RAII 래퍼: 32-bit premultiplied BGRA DIB 서피스와 안티앨리어싱 도형/텍스트.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::Graphics::GdiPlus as gp;
use windows::core::{PCWSTR, w};

/// `PixelFormat32bppPARGB` (Gdiplus PixelFormat.h). DIB 메모리를 그대로 공유한다.
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;

/// `GdiplusStartup`/`GdiplusShutdown` 수명.
pub struct Gdiplus(usize);

impl Gdiplus {
    pub fn startup() -> Option<Self> {
        let input = gp::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0usize;
        let status = unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) };
        (status == gp::Ok).then(|| Self(token))
    }
}

impl Drop for Gdiplus {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) };
    }
}

/// `0xAARRGGBB` 색상에 불투명도 배수를 곱한다.
pub fn fade(argb: u32, opacity: f32) -> u32 {
    let a = ((argb >> 24) as f32 * opacity.clamp(0.0, 1.0)).round() as u32;
    (a << 24) | (argb & 0x00FF_FFFF)
}

/// 불투명 `0xRRGGBB` + 알파(0..=1).
pub fn rgba(rgb: u32, alpha: f32) -> u32 {
    fade(0xFF00_0000 | rgb, alpha)
}

/// 메모리 DC에 선택된 top-down 32bpp DIB + 같은 메모리를 가리키는 PARGB GDI+ 비트맵.
pub struct Surface {
    pub width: i32,
    pub height: i32,
    pub hdc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    image: *mut gp::GpBitmap,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let stride = width.checked_mul(4)?;
        let size = (stride as u32).checked_mul(height as u32)?;
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: size,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(hdc);
                return None;
            };
            let old = SelectObject(hdc, bitmap.into());
            let mut surface = Self { width, height, hdc, bitmap, old, image: null_mut() };
            if old.is_invalid() || bits.is_null() {
                return None;
            }
            let status = gp::GdipCreateBitmapFromScan0(
                width,
                height,
                stride,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(bits as *const u8),
                &mut surface.image,
            );
            (status == gp::Ok).then_some(surface)
        }
    }

    pub fn icon(&self) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
        let mut icon = Default::default();
        let status = unsafe { gp::GdipCreateHICONFromBitmap(self.image, &mut icon) };
        (status == gp::Ok).then_some(icon)
    }

    /// 테스트에서 DIB 픽셀을 직접 읽기 위한 비트맵 정보와 `GetObjectW` 반환값.
    #[cfg(test)]
    pub fn dib(&self) -> (windows::Win32::Graphics::Gdi::BITMAP, i32) {
        use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
        let mut dib = BITMAP::default();
        let bytes = size_of::<BITMAP>() as i32;
        let got = unsafe { GetObjectW(self.bitmap.into(), bytes, Some((&raw mut dib).cast())) };
        (dib, got)
    }

    /// GDI+ 내장 PNG 인코더로 현재 ARGB 서피스를 PNG 파일로 저장한다 (쇼케이스 스크린샷 생성용).
    pub fn save_png(&self, path: &std::path::Path) -> bool {
        // Microsoft GDI+ ImageCodecInfo CLSID for image/png: {557CF406-1A04-11D3-9A73-0000F81EF32E}
        const CLSID_PNG: windows::core::GUID =
            windows::core::GUID::from_u128(0x557c_f406_1a04_11d3_9a73_0000_f81e_f32e);
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return false;
        }
        wide.push(0);
        let status = unsafe {
            gp::GdipSaveImageToFile(
                self.image as *mut gp::GpImage,
                PCWSTR(wide.as_ptr()),
                &CLSID_PNG,
                null_mut(),
            )
        };
        status == gp::Ok
    }

    /// 투명하게 지운 뒤 논리 좌표 배율 `scale`이 적용된 캔버스를 연다.
    pub fn canvas<'a>(&'a self, fonts: &'a Fonts, scale: f32) -> Option<Canvas<'a>> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let mut g = null_mut();
        unsafe {
            if gp::GdipGetImageGraphicsContext(self.image as *mut gp::GpImage, &mut g) != gp::Ok {
                return None;
            }
            let canvas = Canvas { g, fonts };
            if gp::GdipScaleWorldTransform(g, scale, scale, gp::MatrixOrderPrepend) != gp::Ok
                || gp::GdipGraphicsClear(g, 0) != gp::Ok
            {
                return None;
            }
            gp::GdipSetSmoothingMode(g, gp::SmoothingModeHighQuality);
            gp::GdipSetPixelOffsetMode(g, gp::PixelOffsetModeHalf);
            gp::GdipSetCompositingQuality(g, gp::CompositingQualityHighQuality);
            gp::GdipSetTextRenderingHint(g, gp::TextRenderingHintAntiAlias);
            Some(canvas)
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.image.is_null() {
                gp::GdipDisposeImage(self.image as *mut gp::GpImage);
            }
            if !self.old.is_invalid() {
                SelectObject(self.hdc, self.old);
            }
            let _ = DeleteDC(self.hdc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

/// 언어별 기본 UI 폰트 패밀리와 크기별 폰트 캐시.
pub struct Fonts {
    family: *mut gp::GpFontFamily,
    cache: RefCell<HashMap<(u32, bool), *mut gp::GpFont>>,
}

impl Fonts {
    pub fn for_lang(lang: crate::strings::Lang) -> Self {
        let candidates: &[PCWSTR] = match lang {
            crate::strings::Lang::En => &[w!("Segoe UI"), w!("Malgun Gothic")],
            crate::strings::Lang::Ko => &[w!("Malgun Gothic"), w!("Segoe UI")],
            crate::strings::Lang::Ja => &[w!("Yu Gothic UI"), w!("Meiryo"), w!("Malgun Gothic"), w!("Segoe UI")],
            crate::strings::Lang::Zh => &[w!("Microsoft YaHei UI"), w!("Microsoft YaHei"), w!("Malgun Gothic"), w!("Segoe UI")],
        };
        let mut family = null_mut();
        unsafe {
            for name in candidates {
                if gp::GdipCreateFontFamilyFromName(*name, null_mut(), &mut family) == gp::Ok {
                    break;
                }
                family = null_mut();
            }
        }
        Self { family, cache: RefCell::new(HashMap::new()) }
    }

    #[cfg(test)]
    pub fn new() -> Self {
        Self::for_lang(crate::strings::Lang::En)
    }

    fn get(&self, size: f32, bold: bool) -> Option<*mut gp::GpFont> {
        if self.family.is_null() || !size.is_finite() || size <= 0.0 {
            return None;
        }
        let key = (size.to_bits(), bold);
        let mut cache = self.cache.borrow_mut();
        if let Some(&font) = cache.get(&key) {
            return Some(font);
        }
        let mut font = null_mut();
        let style = if bold { gp::FontStyleBold } else { gp::FontStyleRegular };
        if unsafe { gp::GdipCreateFont(self.family, size, style.0, gp::UnitPixel, &mut font) } != gp::Ok {
            return None;
        }
        cache.insert(key, font);
        Some(font)
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for font in self.cache.borrow().values() {
                gp::GdipDeleteFont(*font);
            }
            if !self.family.is_null() {
                gp::GdipDeleteFontFamily(self.family);
            }
        }
    }
}

struct Brush(*mut gp::GpBrush);

impl Brush {
    fn solid(color: u32) -> Self {
        let mut b = null_mut();
        unsafe { gp::GdipCreateSolidFill(color, &mut b) };
        Self(b as *mut gp::GpBrush)
    }

    fn vertical(y0: f32, y1: f32, top: u32, bottom: u32) -> Self {
        let mut b = null_mut();
        let (p0, p1) = (gp::PointF { X: 0.0, Y: y0 - 0.5 }, gp::PointF { X: 0.0, Y: y1 + 0.5 });
        unsafe { gp::GdipCreateLineBrush(&p0, &p1, top, bottom, gp::WrapModeTileFlipXY, &mut b) };
        Self(b as *mut gp::GpBrush)
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { gp::GdipDeleteBrush(self.0) };
    }
}

struct Pen(*mut gp::GpPen);

impl Pen {
    fn new(color: u32, width: f32) -> Self {
        let mut p = null_mut();
        unsafe {
            gp::GdipCreatePen1(color, width, gp::UnitPixel, &mut p);
            gp::GdipSetPenStartCap(p, gp::LineCapRound);
            gp::GdipSetPenEndCap(p, gp::LineCapRound);
            gp::GdipSetPenLineJoin(p, gp::LineJoinRound);
        }
        Self(p)
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        unsafe { gp::GdipDeletePen(self.0) };
    }
}

struct Path(*mut gp::GpPath);

impl Path {
    fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Self {
        let mut p = null_mut();
        let d = (r * 2.0).min(w).min(h).max(0.1);
        unsafe {
            gp::GdipCreatePath(gp::FillModeWinding, &mut p);
            gp::GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            gp::GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            gp::GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            gp::GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            gp::GdipClosePathFigure(p);
        }
        Self(p)
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        unsafe { gp::GdipDeletePath(self.0) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
enum TextLayout {
    Line(Align),
    MiddleEllipsis,
    Notice,
}

/// 한 프레임 동안 유효한 GDI+ Graphics.
pub struct Canvas<'a> {
    g: *mut gp::GpGraphics,
    fonts: &'a Fonts,
}

impl Canvas<'_> {
    pub fn translate(&self, dx: f32, dy: f32) {
        unsafe {
            gp::GdipTranslateWorldTransform(self.g, dx, dy, gp::MatrixOrderPrepend);
        }
    }

    pub fn reset_transform(&self, scale: f32) {
        unsafe {
            gp::GdipResetWorldTransform(self.g);
            gp::GdipScaleWorldTransform(self.g, scale, scale, gp::MatrixOrderPrepend);
        }
    }

    pub fn fill_round_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        let (path, brush) = (Path::round_rect(x, y, w, h, r), Brush::solid(color));
        unsafe { gp::GdipFillPath(self.g, brush.0, path.0) };
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_round_rect_vgradient(&self, x: f32, y: f32, w: f32, h: f32, r: f32, top: u32, bottom: u32) {
        let (path, brush) = (Path::round_rect(x, y, w, h, r), Brush::vertical(y, y + h, top, bottom));
        unsafe { gp::GdipFillPath(self.g, brush.0, path.0) };
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_round_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: u32) {
        let (path, pen) = (Path::round_rect(x, y, w, h, r), Pen::new(color, width));
        unsafe { gp::GdipDrawPath(self.g, pen.0, path.0) };
    }

    /// 이후 그리기를 둥근 사각형 안으로 제한한다.
    pub fn clip_round_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let path = Path::round_rect(x, y, w, h, r);
        unsafe { gp::GdipSetClipPath(self.g, path.0, gp::CombineModeReplace) };
    }

    pub fn reset_clip(&self) {
        unsafe { gp::GdipResetClip(self.g) };
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: u32) {
        let brush = Brush::solid(color);
        unsafe { gp::GdipFillEllipse(self.g, brush.0, cx - r, cy - r, r * 2.0, r * 2.0) };
    }

    pub fn fill_circle_vgradient(&self, cx: f32, cy: f32, r: f32, top: u32, bottom: u32) {
        let brush = Brush::vertical(cy - r, cy + r, top, bottom);
        unsafe { gp::GdipFillEllipse(self.g, brush.0, cx - r, cy - r, r * 2.0, r * 2.0) };
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        let pen = Pen::new(color, width);
        unsafe { gp::GdipDrawEllipse(self.g, pen.0, cx - r, cy - r, r * 2.0, r * 2.0) };
    }

    /// 각도는 GDI+ 규약(0° = 3시 방향, 시계 방향 증가).
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, width: f32, color: u32) {
        if sweep.abs() < 0.1 {
            return;
        }
        let pen = Pen::new(color, width);
        unsafe { gp::GdipDrawArc(self.g, pen.0, cx - r, cy - r, r * 2.0, r * 2.0, start, sweep) };
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32) {
        let pen = Pen::new(color, width);
        unsafe { gp::GdipDrawLine(self.g, pen.0, x1, y1, x2, y2) };
    }

    pub fn polyline(&self, points: &[(f32, f32)], width: f32, color: u32) {
        if points.len() < 2 {
            return;
        }
        let Ok(count) = i32::try_from(points.len()) else { return };
        let pen = Pen::new(color, width);
        let pts: Vec<gp::PointF> = points.iter().map(|&(x, y)| gp::PointF { X: x, Y: y }).collect();
        unsafe { gp::GdipDrawLines(self.g, pen.0, pts.as_ptr(), count) };
    }

    fn format(layout: TextLayout) -> Option<*mut gp::GpStringFormat> {
        let mut f = null_mut();
        let horizontal = match layout {
            TextLayout::Line(Align::Center) => gp::StringAlignmentCenter,
            TextLayout::Line(Align::Right) => gp::StringAlignmentFar,
            _ => gp::StringAlignmentNear,
        };
        let flags = if matches!(layout, TextLayout::Notice) { 0 } else { gp::StringFormatFlagsNoWrap.0 };
        let trimming = if matches!(layout, TextLayout::MiddleEllipsis) {
            gp::StringTrimmingEllipsisPath
        } else {
            gp::StringTrimmingEllipsisCharacter
        };
        unsafe {
            if gp::GdipCreateStringFormat(flags, 0, &mut f) != gp::Ok {
                return None;
            }
            gp::GdipSetStringFormatAlign(f, horizontal);
            gp::GdipSetStringFormatLineAlign(f, gp::StringAlignmentCenter);
            gp::GdipSetStringFormatTrimming(f, trimming);
        }
        Some(f)
    }

    /// 상자 안에 세로 가운데 정렬로 한 줄 텍스트를 그린다 (넘치면 말줄임).
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, size: f32, bold: bool, color: u32, align: Align) {
        let rect = gp::RectF { X: x, Y: y, Width: w, Height: h };
        self.draw_text(s, rect, size, bold, color, TextLayout::Line(align));
    }

    /// 좁은 상자에서도 이름 끝의 확장자나 항목 수를 볼 수 있게 가운데를 생략한다.
    pub fn text_with_middle_ellipsis(&self, text: &str, rect: crate::model::Rect, size: f32, bold: bool, color: u32) {
        let bounds = gp::RectF { X: rect.x, Y: rect.y, Width: rect.w, Height: rect.h };
        self.draw_text(text, bounds, size, bold, color, TextLayout::MiddleEllipsis);
    }

    pub fn wrapped_notice(&self, text: &str, rect: crate::model::Rect, color: u32) {
        let bounds = gp::RectF { X: rect.x, Y: rect.y, Width: rect.w, Height: rect.h };
        self.draw_text(text, bounds, 10.5, true, color, TextLayout::Notice);
    }

    fn draw_text(&self, s: &str, rect: gp::RectF, size: f32, bold: bool, color: u32, layout: TextLayout) {
        if s.is_empty() || rect.Width <= 1.0 || rect.Height <= 0.0 {
            return;
        }
        let Some(font) = self.fonts.get(size, bold) else { return };
        let wide: Vec<u16> = s.encode_utf16().collect();
        let Ok(length) = i32::try_from(wide.len()) else { return };
        let Some(fmt) = Self::format(layout) else { return };
        let brush = Brush::solid(color);
        unsafe {
            gp::GdipDrawString(self.g, PCWSTR(wide.as_ptr()), length, font, &rect, fmt, brush.0);
            gp::GdipDeleteStringFormat(fmt);
        }
    }

    /// `text`와 같은 서식으로 측정한 폭.
    pub fn text_width(&self, s: &str, size: f32, bold: bool) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        let Ok(length) = i32::try_from(wide.len()) else { return 0.0 };
        let Some(font) = self.fonts.get(size, bold) else { return 0.0 };
        let Some(fmt) = Self::format(TextLayout::Line(Align::Left)) else { return 0.0 };
        // GDI+ interprets a zero-size layout as an unbounded point layout.
        let layout = gp::RectF::default();
        let mut bbox = gp::RectF::default();
        unsafe {
            let status = gp::GdipMeasureString(
                self.g,
                PCWSTR(wide.as_ptr()),
                length,
                font,
                &layout,
                fmt,
                &mut bbox,
                null_mut(),
                null_mut(),
            );
            gp::GdipDeleteStringFormat(fmt);
            if status == gp::Ok { bbox.Width } else { 0.0 }
        }
    }
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        unsafe { gp::GdipDeleteGraphics(self.g) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAP, GetCurrentObject, GetObjectW, OBJ_BITMAP};

    #[test]
    fn save_png_preserves_windows_names_and_rejects_embedded_nul() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let _graphics = Gdiplus::startup().unwrap();
        let surface = Surface::new(8, 8).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut name = OsString::from("미리 보기-");
        name.push(OsString::from_wide(&[0xD800]));
        name.push(".png");
        let path = dir.path().join(name);
        assert!(surface.save_png(&path));
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));

        let existing = dir.path().join("existing.png");
        std::fs::write(&existing, b"keep this file").unwrap();
        let mut invalid = existing.clone().into_os_string();
        invalid.push("\0suffix.png");
        assert!(!surface.save_png(std::path::Path::new(&invalid)));
        assert_eq!(std::fs::read(existing).unwrap(), b"keep this file");
    }

    #[test]
    fn rejects_invalid_dib_dimensions_before_allocation() {
        for (width, height) in [(0, 1), (1, 0), (-1, 2), (1, i32::MIN), (i32::MAX, 1), (65_536, 65_536)] {
            assert!(Surface::new(width, height).is_none(), "{width} x {height}");
        }
    }

    #[test]
    fn font_cache_uses_the_requested_size_and_only_stores_valid_fonts() {
        let _graphics = Gdiplus::startup().unwrap();
        let fonts = Fonts::new();
        for size in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(fonts.get(size, false).is_none());
        }
        assert!(fonts.cache.borrow().is_empty());
        for size in [12.01, 12.09] {
            let font = fonts.get(size, false).unwrap();
            let mut actual = 0.0;
            assert_eq!(unsafe { gp::GdipGetFontSize(font, &mut actual) }, gp::Ok);
            assert_eq!(actual, size);
            assert_eq!(fonts.get(size, false), Some(font));
        }
        assert_eq!(fonts.cache.borrow().len(), 2);
    }

    #[test]
    fn text_width_measures_the_full_line_independently_of_canvas_size() {
        let _graphics = Gdiplus::startup().unwrap();
        let fonts = Fonts::new();
        let surface = Surface::new(16, 16).unwrap();
        let canvas = surface.canvas(&fonts, 1.0).unwrap();
        let line = "A".repeat(640);
        let full = canvas.text_width(&line, 13.5, true);
        assert!(full > 4096.0, "{full}");
        assert!(canvas.text_width(&line[..320], 13.5, true) < full);
    }

    #[test]
    fn layered_surface_contains_premultiplied_alpha_and_clears_each_frame() {
        let _graphics = Gdiplus::startup().unwrap();
        let fonts = Fonts::new();
        let surface = Surface::new(32, 32).unwrap();
        assert_eq!(unsafe { GetCurrentObject(surface.hdc, OBJ_BITMAP) }, HGDIOBJ::from(surface.bitmap));
        let mut dib = BITMAP::default();
        let bytes = size_of::<BITMAP>() as i32;
        assert_eq!(unsafe {
            GetObjectW(surface.bitmap.into(), bytes, Some((&raw mut dib).cast()))
        }, bytes);
        assert!(!dib.bmBits.is_null());
        let center = unsafe { dib.bmBits.cast::<u32>().add(16 * 32 + 16) };
        surface.canvas(&fonts, 1.0).unwrap().fill_circle(16.0, 16.0, 8.0, 0x80FF0000);
        let pixel = unsafe { center.read() };
        let alpha = pixel >> 24;
        assert!((127..=128).contains(&alpha));
        assert_eq!(pixel & 0x00FF_FFFF, alpha << 16);
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(surface.canvas(&fonts, scale).is_none());
            assert_eq!(unsafe { center.read() }, pixel);
        }
        drop(surface.canvas(&fonts, 1.0).unwrap());
        assert_eq!(unsafe { center.read() }, 0);
    }
}

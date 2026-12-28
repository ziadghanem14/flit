//! طيارة ورق بتطير فوق سطح المكتب نفسه (ويندوز).
//! نافذة شفافة فوق كل النوافذ، ما بتستقبلش ضغطات، وبتختفي بعد الرحلة.
//! مرسومة بـ Win32/GDI مباشرة من غير أي مكتبات خارجية.

/// direction: 1 = طالعة من الجهاز (إرسال)، -1 = داخلة للجهاز (استقبال)
pub fn fly(direction: i32, label: &str) {
    #[cfg(windows)]
    {
        let label = label.to_string();
        std::thread::spawn(move || unsafe {
            win::run(direction, &label);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (direction, label);
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    type Hwnd = *mut c_void;
    type Hdc = *mut c_void;
    type Hinstance = *mut c_void;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_SHOW: i32 = 5;
    const WM_DESTROY: u32 = 0x0002;
    const WM_PAINT: u32 = 0x000F;
    const WM_TIMER: u32 = 0x0113;
    const LWA_COLORKEY: u32 = 0x0000_0001;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const TRANSPARENT_BK: i32 = 1;
    const DT_CENTER: u32 = 0x0000_0001;
    const DT_VCENTER: u32 = 0x0000_0004;
    const DT_SINGLELINE: u32 = 0x0000_0020;
    const KEY: u32 = rgb(255, 0, 255); // لون الشفافية

    const fn rgb(r: u8, g: u8, b: u8) -> u32 {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: Wparam,
        l_param: Lparam,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: Hdc,
        f_erase: i32,
        rc_paint: Rect,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(wc: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: Hwnd,
            menu: *mut c_void,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn UpdateWindow(hwnd: Hwnd) -> i32;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, w: Wparam, l: Lparam) -> Lresult;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> Lresult;
        fn PostQuitMessage(code: i32);
        fn SetTimer(hwnd: Hwnd, id: usize, ms: u32, proc: *mut c_void) -> usize;
        fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
        fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn BeginPaint(hwnd: Hwnd, ps: *mut PaintStruct) -> Hdc;
        fn EndPaint(hwnd: Hwnd, ps: *const PaintStruct) -> i32;
        fn SetLayeredWindowAttributes(hwnd: Hwnd, key: u32, alpha: u8, flags: u32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn FillRect(hdc: Hdc, rect: *const Rect, brush: *mut c_void) -> i32;
        fn DrawTextW(hdc: Hdc, text: *const u16, len: i32, rect: *mut Rect, format: u32) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
        fn CreatePen(style: i32, width: i32, color: u32) -> *mut c_void;
        fn SelectObject(hdc: Hdc, obj: *mut c_void) -> *mut c_void;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn Polygon(hdc: Hdc, points: *const Point, count: i32) -> i32;
        fn Ellipse(hdc: Hdc, l: i32, t: i32, r: i32, b: i32) -> i32;
        fn RoundRect(hdc: Hdc, l: i32, t: i32, r: i32, b: i32, ew: i32, eh: i32) -> i32;
        fn MoveToEx(hdc: Hdc, x: i32, y: i32, old: *mut Point) -> i32;
        fn LineTo(hdc: Hdc, x: i32, y: i32) -> i32;
        fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
        fn SetTextColor(hdc: Hdc, color: u32) -> u32;
        fn CreateFontW(
            h: i32, w: i32, esc: i32, orient: i32, weight: i32,
            italic: u32, underline: u32, strike: u32, charset: u32,
            out_prec: u32, clip_prec: u32, quality: u32, pitch_family: u32,
            face: *const u16,
        ) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
    }

    struct Flight {
        start: Instant,
        direction: i32,
        label: String,
        width: i32,
        height: i32,
    }

    static BUSY: AtomicBool = AtomicBool::new(false);
    static mut FLIGHT: Option<Flight> = None;
    const DURATION: f64 = 2.8;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn cubic(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), t: f64) -> (f64, f64) {
        let u = 1.0 - t;
        (
            u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
            u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
        )
    }

    fn path(f: &Flight, t: f64) -> (f64, f64) {
        let w = f.width as f64;
        let h = f.height as f64;
        let tt = if f.direction >= 0 { t } else { 1.0 - t };
        cubic(
            (-160.0, h * 0.66),
            (w * 0.32, h * 0.10),
            (w * 0.68, h * 0.10),
            (w + 160.0, h * 0.40),
            tt,
        )
    }

    unsafe fn brush(hdc: Hdc, color: u32) -> *mut c_void {
        let b = CreateSolidBrush(color);
        SelectObject(hdc, b);
        b
    }

    unsafe fn pen(hdc: Hdc, width: i32, color: u32) -> *mut c_void {
        let p = CreatePen(0, width, color);
        SelectObject(hdc, p);
        p
    }

    unsafe fn poly(hdc: Hdc, pts: &[(f64, f64)], fill: u32, outline: u32) {
        let b = brush(hdc, fill);
        let p = pen(hdc, 2, outline);
        let points: Vec<Point> = pts
            .iter()
            .map(|&(x, y)| Point { x: x as i32, y: y as i32 })
            .collect();
        Polygon(hdc, points.as_ptr(), points.len() as i32);
        DeleteObject(b);
        DeleteObject(p);
    }

    unsafe fn draw(hdc: Hdc, f: &Flight) {
        let full = Rect { left: 0, top: 0, right: f.width, bottom: f.height };
        let bg = CreateSolidBrush(KEY);
        FillRect(hdc, &full, bg);
        DeleteObject(bg);

        let t = (f.start.elapsed().as_secs_f64() / DURATION).clamp(0.0, 1.0);
        // مسار نقطي ورا الطيارة
        for i in 0..=36 {
            let q = path(f, t * i as f64 / 36.0);
            let r = 2.0 + (i as f64 / 36.0) * 4.0;
            let b = brush(hdc, rgb(221, 113, 64));
            let p = pen(hdc, 1, rgb(221, 113, 64));
            Ellipse(
                hdc,
                (q.0 - r) as i32,
                (q.1 + 52.0 - r) as i32,
                (q.0 + r) as i32,
                (q.1 + 52.0 + r) as i32,
            );
            DeleteObject(b);
            DeleteObject(p);
        }

        let pos = path(f, t);
        let ahead = path(f, (t + 0.02).min(1.0));
        let ang = (ahead.1 - pos.1).atan2(ahead.0 - pos.0);
        let scale = 1.5;
        let rot = |x: f64, y: f64| {
            (
                pos.0 + (x * ang.cos() - y * ang.sin()) * scale,
                pos.1 + (x * ang.sin() + y * ang.cos()) * scale,
            )
        };
        // ظل
        let b = brush(hdc, rgb(190, 170, 150));
        let p = pen(hdc, 1, rgb(190, 170, 150));
        Ellipse(hdc, (pos.0 - 70.0) as i32, (pos.1 + 58.0) as i32, (pos.0 + 70.0) as i32, (pos.1 + 82.0) as i32);
        DeleteObject(b);
        DeleteObject(p);
        // جسم الطيارة
        poly(hdc, &[rot(72.0, 0.0), rot(-58.0, -38.0), rot(-30.0, 0.0)], rgb(255, 250, 240), rgb(180, 150, 110));
        poly(hdc, &[rot(72.0, 0.0), rot(-30.0, 0.0), rot(-58.0, 40.0)], rgb(240, 223, 194), rgb(180, 150, 110));
        poly(hdc, &[rot(72.0, 0.0), rot(-30.0, 0.0), rot(-44.0, 18.0)], rgb(226, 205, 166), rgb(180, 150, 110));
        // خط برتقالي
        let p = pen(hdc, 6, rgb(239, 132, 56));
        let a = rot(38.0, -8.0);
        let c = rot(-24.0, -24.0);
        MoveToEx(hdc, a.0 as i32, a.1 as i32, null_mut());
        LineTo(hdc, c.0 as i32, c.1 as i32);
        DeleteObject(p);
        // ختم
        let s = rot(-18.0, -13.0);
        let b = brush(hdc, rgb(239, 132, 56));
        let p = pen(hdc, 1, rgb(239, 132, 56));
        Ellipse(hdc, (s.0 - 11.0) as i32, (s.1 - 11.0) as i32, (s.0 + 11.0) as i32, (s.1 + 11.0) as i32);
        DeleteObject(b);
        DeleteObject(p);

        // شريط اسم الملف تحت الطيارة
        if !f.label.is_empty() {
            let label: String = f.label.chars().take(42).collect();
            let w = (label.chars().count() as i32 * 11 + 44).clamp(120, 560);
            let x = (pos.0 as i32 - w / 2).clamp(8, (f.width - w - 8).max(8));
            let y = (pos.1 as i32 + 96).clamp(8, (f.height - 56).max(8));
            let b = brush(hdc, rgb(255, 250, 240));
            let p = pen(hdc, 2, rgb(231, 213, 184));
            RoundRect(hdc, x, y, x + w, y + 44, 22, 22);
            DeleteObject(b);
            DeleteObject(p);
            let font = CreateFontW(
                -19, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 0, 0,
                wide("Segoe UI").as_ptr(),
            );
            SelectObject(hdc, font);
            SetBkMode(hdc, TRANSPARENT_BK);
            SetTextColor(hdc, rgb(34, 48, 74));
            let text = wide(&label);
            let mut rect = Rect { left: x + 10, top: y, right: x + w - 10, bottom: y + 44 };
            DrawTextW(hdc, text.as_ptr(), -1, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            DeleteObject(font);
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, w: Wparam, l: Lparam) -> Lresult {
        match msg {
            WM_TIMER => {
                let done = match &*(&raw const FLIGHT) {
                    Some(f) => f.start.elapsed().as_secs_f64() >= DURATION,
                    None => true,
                };
                if done {
                    KillTimer(hwnd, 1);
                    DestroyWindow(hwnd);
                } else {
                    InvalidateRect(hwnd, std::ptr::null(), 1);
                }
                0
            }
            WM_PAINT => {
                let mut ps: PaintStruct = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                if let Some(f) = &*(&raw const FLIGHT) {
                    draw(hdc, f);
                }
                EndPaint(hwnd, &ps);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    pub unsafe fn run(direction: i32, label: &str) {
        if BUSY.swap(true, Ordering::SeqCst) {
            return; // طيارة واحدة في السما كفاية
        }
        let width = GetSystemMetrics(SM_CXSCREEN).max(640);
        let height = GetSystemMetrics(SM_CYSCREEN).max(480);
        FLIGHT = Some(Flight {
            start: Instant::now(),
            direction,
            label: label.to_string(),
            width,
            height,
        });
        let class_name = wide("TayaraWaraqaOverlay");
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            wide("طيّارة ورق").as_ptr(),
            WS_POPUP,
            0,
            0,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            BUSY.store(false, Ordering::SeqCst);
            return;
        }
        SetLayeredWindowAttributes(hwnd, KEY, 0, LWA_COLORKEY);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetTimer(hwnd, 1, 16, null_mut());
        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        FLIGHT = None;
        BUSY.store(false, Ordering::SeqCst);
    }
}

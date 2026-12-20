//! Find buttons and text by name in other apps through Windows UI Automation (the same
//! interface screen readers use). Chrome only builds this tree when asked, so we wake it.

#[cfg(target_os = "windows")]
mod imp {
    use uiautomation::patterns::UIInvokePattern;
    use uiautomation::types::{Handle, PropertyConditionFlags, TreeScope, UIProperty};
    use uiautomation::variants::Variant;
    use uiautomation::{UIAutomation, UIElement};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
        SendMessageTimeoutW, WindowFromPoint, GA_ROOT, SMTO_ABORTIFHUNG, WM_KEYDOWN, WM_KEYUP,
    };

    const BUTTON: i32 = 50000; // UIA_ButtonControlTypeId
    const WM_GETOBJECT: u32 = 0x003D;

    pub struct Target {
        pub el: UIElement,
        pub top: isize,
        pub rect: (i32, i32, i32, i32), // left, top, right, bottom
        pub name: String,
        pub title: String,
    }

    pub struct Uia {
        a: UIAutomation,
    }

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    pub fn title_of(top: isize) -> String {
        let h = top as HWND;
        unsafe {
            let len = GetWindowTextLengthW(h);
            let mut buf = vec![0u16; (len.max(0) + 1) as usize];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    unsafe extern "system" fn collect_top(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut Vec<isize>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid != GetCurrentProcessId() && IsWindowVisible(h) != 0 && IsIconic(h) == 0 && GetWindowTextLengthW(h) > 0 {
            out.push(h as isize);
        }
        1
    }

    unsafe extern "system" fn collect_render(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut Vec<isize>);
        if class_of(h).starts_with("Chrome_RenderWidgetHostHWND") {
            out.push(h as isize);
        }
        1
    }

    /// Visible, not minimized windows of other apps, front-most first.
    pub fn top_windows() -> Vec<isize> {
        let mut v: Vec<isize> = Vec::new();
        unsafe { EnumWindows(Some(collect_top), &mut v as *mut _ as LPARAM) };
        // the window the user is working in goes first
        let fg = unsafe { GetForegroundWindow() } as isize;
        if let Some(i) = v.iter().position(|&h| h == fg) {
            let f = v.remove(i);
            v.insert(0, f);
        }
        v
    }

    fn render_children(top: isize) -> Vec<isize> {
        let mut v: Vec<isize> = Vec::new();
        unsafe { EnumChildWindows(top as HWND, Some(collect_render), &mut v as *mut _ as LPARAM) };
        v
    }

    /// Ask Chrome and Chromium browsers to switch on their accessibility tree.
    pub fn wake(top: isize) {
        for h in render_children(top) {
            let mut res: usize = 0;
            unsafe { SendMessageTimeoutW(h as HWND, WM_GETOBJECT, 0, 1, SMTO_ABORTIFHUNG, 150, &mut res) };
        }
    }

    pub fn alive(top: isize) -> bool {
        unsafe { IsWindow(top as HWND) != 0 && IsIconic(top as HWND) == 0 }
    }

    pub fn is_foreground(top: isize) -> bool {
        unsafe { GetForegroundWindow() as isize == top }
    }

    /// Is the screen point really showing this window (not covered by another one)?
    pub fn point_on(top: isize, x: i32, y: i32) -> bool {
        unsafe {
            let h = WindowFromPoint(POINT { x, y });
            !h.is_null() && GetAncestor(h, GA_ROOT) as isize == top
        }
    }

    /// Press Enter inside the browser page even when it isn't the active window.
    pub fn post_enter(top: isize) {
        let targets = {
            let r = render_children(top);
            if r.is_empty() { vec![top] } else { r }
        };
        for h in targets {
            unsafe {
                PostMessageW(h as HWND, WM_KEYDOWN, 0x0D, 0x001C_0001);
                PostMessageW(h as HWND, WM_KEYUP, 0x0D, 0xC01C_0001u32 as isize);
            }
        }
    }

    pub fn rect_of(el: &UIElement) -> Option<(i32, i32, i32, i32)> {
        let r = el.get_bounding_rectangle().ok()?;
        let (l, t, rr, b) = (r.get_left(), r.get_top(), r.get_right(), r.get_bottom());
        (rr - l >= 10 && b - t >= 4).then_some((l, t, rr, b))
    }

    impl Uia {
        pub fn new() -> Result<Uia, String> {
            UIAutomation::new()
                .or_else(|_| UIAutomation::new_direct())
                .map(|a| Uia { a })
                .map_err(|e| format!("Windows UI Automation isn't available: {e}"))
        }

        fn name_cond(&self, text: &str, button: bool) -> Option<uiautomation::core::UICondition> {
            let name = self
                .a
                .create_property_condition(UIProperty::Name, Variant::from(text), Some(PropertyConditionFlags::All))
                .ok()?;
            if !button {
                return Some(name);
            }
            let kind = self.a.create_property_condition(UIProperty::ControlType, Variant::from(BUTTON), None).ok()?;
            self.a.create_and_condition(kind, name).ok()
        }

        fn root(&self, top: isize) -> Option<UIElement> {
            self.a.element_from_handle(Handle::from(top)).ok()
        }

        /// Find a button whose name contains `name` in any visible window (front-most first).
        pub fn find_button(&self, name: &str) -> Option<Target> {
            for top in top_windows() {
                wake(top);
                let Some(root) = self.root(top) else { continue };
                let Some(cond) = self.name_cond(name, true) else { return None };
                if let Ok(el) = root.find_first(TreeScope::Descendants, &cond) {
                    if let Some(rect) = rect_of(&el) {
                        let found = el.get_name().unwrap_or_default();
                        return Some(Target { el, top, rect, name: found, title: title_of(top) });
                    }
                }
            }
            None
        }

        /// An enabled, on-screen button in the same window whose name contains `name`.
        pub fn find_button_in(&self, top: isize, name: &str) -> Option<UIElement> {
            let root = self.root(top)?;
            let cond = self.name_cond(name, true)?;
            let el = root.find_first(TreeScope::Descendants, &cond).ok()?;
            (el.is_enabled().unwrap_or(false) && !el.is_offscreen().unwrap_or(true)).then_some(el)
        }

        /// The first of `texts` that shows up anywhere in the window, with the full text found.
        pub fn find_text(&self, top: isize, texts: &[String]) -> Option<(String, String)> {
            let root = self.root(top)?;
            for t in texts.iter().filter(|t| !t.trim().is_empty()) {
                let cond = self.name_cond(t.trim(), false)?;
                if let Ok(el) = root.find_first(TreeScope::Descendants, &cond) {
                    return Some((t.clone(), el.get_name().unwrap_or_default()));
                }
            }
            None
        }
    }

    /// Press a button without moving the mouse; fall back to a normal click.
    pub fn press(el: &UIElement) -> Result<(), String> {
        if let Ok(p) = el.get_pattern::<UIInvokePattern>() {
            if p.invoke().is_ok() {
                return Ok(());
            }
        }
        el.click().map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! macOS: the Accessibility API (AXUIElement), the Mac version of UI Automation.
    //! Chrome builds its tree for it once AXManualAccessibility is switched on (like waking it on Windows).
    //! `top` is the app's process id.
    use std::ffi::c_void;
    type Ref = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Size {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    struct Range {
        loc: isize,
        len: isize,
    }
    #[repr(C)]
    struct ArrayCallBacks {
        _p: [usize; 5],
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRetain(cf: Ref) -> Ref;
        fn CFRelease(cf: Ref);
        fn CFGetTypeID(cf: Ref) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, enc: u32, ext: u8) -> Ref;
        fn CFStringGetLength(s: Ref) -> isize;
        fn CFStringGetBytes(s: Ref, r: Range, enc: u32, loss: u8, ext: u8, buf: *mut u8, max: isize, used: *mut isize) -> isize;
        fn CFArrayGetCount(a: Ref) -> isize;
        fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
        fn CFArrayCreate(alloc: Ref, values: *const Ref, n: isize, cb: *const ArrayCallBacks) -> Ref;
        fn CFBooleanGetValue(b: Ref) -> u8;
        fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> u8;
        fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
        static kCFTypeArrayCallBacks: ArrayCallBacks;
        static kCFBooleanTrue: Ref;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXUIElementCreateApplication(pid: i32) -> Ref;
        fn AXUIElementCreateSystemWide() -> Ref;
        fn AXUIElementCopyAttributeValue(el: Ref, attr: Ref, out: *mut Ref) -> i32;
        fn AXUIElementCopyMultipleAttributeValues(el: Ref, attrs: Ref, opts: u32, out: *mut Ref) -> i32;
        fn AXUIElementSetAttributeValue(el: Ref, attr: Ref, v: Ref) -> i32;
        fn AXUIElementPerformAction(el: Ref, action: Ref) -> i32;
        fn AXUIElementCopyElementAtPosition(app: Ref, x: f32, y: f32, out: *mut Ref) -> i32;
        fn AXUIElementGetPid(el: Ref, pid: *mut i32) -> i32;
        fn AXUIElementSetMessagingTimeout(el: Ref, secs: f32) -> i32;
        fn AXValueGetValue(v: Ref, kind: u32, out: *mut c_void) -> u8;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(opt: u32, rel: u32) -> Ref;
        fn CGEventCreateKeyboardEvent(src: Ref, key: u16, down: bool) -> Ref;
        fn CGEventPostToPid(pid: i32, ev: Ref);
    }

    const UTF8: u32 = 0x0800_0100;

    /// An owned Core Foundation object (released when dropped).
    struct Cf(Ref);
    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) }
            }
        }
    }

    fn cfs(s: &str) -> Cf {
        Cf(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    fn string_of(r: Ref) -> Option<String> {
        unsafe {
            if r.is_null() || CFGetTypeID(r) != CFStringGetTypeID() {
                return None;
            }
            let n = CFStringGetLength(r);
            let range = || Range { loc: 0, len: n };
            let mut need = 0isize;
            CFStringGetBytes(r, range(), UTF8, b'?', 0, std::ptr::null_mut(), 0, &mut need);
            let mut buf = vec![0u8; need.max(0) as usize];
            let mut used = 0isize;
            CFStringGetBytes(r, range(), UTF8, b'?', 0, buf.as_mut_ptr(), need, &mut used);
            buf.truncate(used.max(0) as usize);
            Some(String::from_utf8_lossy(&buf).into_owned())
        }
    }

    /// A page element (button, text...) in another app.
    pub struct AxEl(Ref);
    unsafe impl Send for AxEl {}
    unsafe impl Sync for AxEl {}
    impl Clone for AxEl {
        fn clone(&self) -> Self {
            AxEl(unsafe { CFRetain(self.0) })
        }
    }
    impl Drop for AxEl {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }
    impl AxEl {
        /// takes ownership of a +1 reference
        fn own(r: Ref) -> Option<AxEl> {
            (!r.is_null()).then(|| AxEl(r))
        }
        /// keeps a reference borrowed from an array
        fn borrow(r: Ref) -> Option<AxEl> {
            (!r.is_null()).then(|| AxEl(unsafe { CFRetain(r) }))
        }
        fn attr(&self, name: &str) -> Option<Cf> {
            let a = cfs(name);
            let mut out: Ref = std::ptr::null();
            let err = unsafe { AXUIElementCopyAttributeValue(self.0, a.0, &mut out) };
            (err == 0 && !out.is_null()).then(|| Cf(out))
        }
        fn text(&self, name: &str) -> Option<String> {
            self.attr(name).and_then(|v| string_of(v.0))
        }
        fn flag(&self, name: &str) -> Option<bool> {
            let v = self.attr(name)?;
            unsafe { (CFGetTypeID(v.0) == CFBooleanGetTypeID()).then(|| CFBooleanGetValue(v.0) != 0) }
        }
        fn pid(&self) -> Option<i32> {
            let mut pid = 0;
            (unsafe { AXUIElementGetPid(self.0, &mut pid) } == 0).then_some(pid)
        }
    }

    pub struct Target {
        pub el: AxEl,
        pub top: isize,
        pub rect: (i32, i32, i32, i32),
        pub name: String,
        pub title: String,
    }

    pub struct Uia {
        keys: Cf, // [AXRole, AXTitle, AXDescription, AXValue, AXChildren]
    }

    const NODE_LIMIT: usize = 15_000;

    fn app(pid: i32) -> Option<AxEl> {
        let a = AxEl::own(unsafe { AXUIElementCreateApplication(pid) })?;
        unsafe { AXUIElementSetMessagingTimeout(a.0, 0.5) };
        Some(a)
    }

    /// Visible apps with windows, front-most first (not Tapline itself).
    fn app_pids() -> Vec<i32> {
        let mut out: Vec<i32> = Vec::new();
        unsafe {
            // on-screen only, no desktop elements
            let list = Cf(CGWindowListCopyWindowInfo(1 | 16, 0));
            if list.0.is_null() {
                return out;
            }
            let (k_pid, k_layer) = (cfs("kCGWindowOwnerPID"), cfs("kCGWindowLayer"));
            let me = std::process::id() as i32;
            for i in 0..CFArrayGetCount(list.0) {
                let d = CFArrayGetValueAtIndex(list.0, i);
                let num = |k: &Cf| {
                    let v = CFDictionaryGetValue(d, k.0);
                    let mut n: i64 = 0;
                    (!v.is_null() && CFNumberGetValue(v, 4, &mut n as *mut i64 as *mut c_void) != 0).then_some(n)
                };
                if num(&k_layer) != Some(0) {
                    continue;
                }
                if let Some(pid) = num(&k_pid).map(|n| n as i32) {
                    if pid != me && !out.contains(&pid) {
                        out.push(pid);
                    }
                }
            }
        }
        out
    }

    pub fn rect_of(el: &AxEl) -> Option<(i32, i32, i32, i32)> {
        let mut p = Point::default();
        let mut s = Size::default();
        unsafe {
            let pv = el.attr("AXPosition")?;
            let sv = el.attr("AXSize")?;
            if AXValueGetValue(pv.0, 1, &mut p as *mut Point as *mut c_void) == 0 || AXValueGetValue(sv.0, 2, &mut s as *mut Size as *mut c_void) == 0 {
                return None;
            }
        }
        let (l, t) = (p.x.round() as i32, p.y.round() as i32);
        let (r, b) = ((p.x + s.w).round() as i32, (p.y + s.h).round() as i32);
        (r - l >= 10 && b - t >= 4).then_some((l, t, r, b))
    }

    impl Uia {
        pub fn new() -> Result<Uia, String> {
            if unsafe { AXIsProcessTrusted() } == 0 {
                return Err("Allow Tapline in System Settings, Privacy & Security, Accessibility, then start Watch again.".into());
            }
            let names = ["AXRole", "AXTitle", "AXDescription", "AXValue", "AXChildren"].map(cfs);
            let refs: Vec<Ref> = names.iter().map(|c| c.0).collect();
            let keys = Cf(unsafe { CFArrayCreate(std::ptr::null(), refs.as_ptr(), refs.len() as isize, &kCFTypeArrayCallBacks) });
            if keys.0.is_null() {
                return Err("macOS Accessibility isn't available".into());
            }
            Ok(Uia { keys })
        }

        /// Role, its words (title / description / value) and children, in one call.
        fn node(&self, el: &AxEl) -> Option<(String, Vec<String>, Vec<AxEl>)> {
            let mut out: Ref = std::ptr::null();
            if unsafe { AXUIElementCopyMultipleAttributeValues(el.0, self.keys.0, 0, &mut out) } != 0 || out.is_null() {
                return None;
            }
            let vals = Cf(out);
            unsafe {
                let get = |i: isize| if i < CFArrayGetCount(vals.0) { CFArrayGetValueAtIndex(vals.0, i) } else { std::ptr::null() };
                let role = string_of(get(0)).unwrap_or_default();
                let words: Vec<String> = (1..4).filter_map(|i| string_of(get(i))).filter(|s| !s.is_empty()).collect();
                let mut kids = Vec::new();
                let ch = get(4);
                if !ch.is_null() && CFGetTypeID(ch) == CFArrayGetTypeID() {
                    for i in 0..CFArrayGetCount(ch) {
                        if let Some(k) = AxEl::borrow(CFArrayGetValueAtIndex(ch, i)) {
                            kids.push(k);
                        }
                    }
                }
                Some((role, words, kids))
            }
        }

        /// Walk an app's windows; `last_first` searches from the end of the page (dialogs live there).
        fn find_in(&self, pid: i32, last_first: bool, mut hit: impl FnMut(&str, &[String]) -> bool) -> Option<(AxEl, Vec<String>, String)> {
            let a = app(pid)?;
            // ask Chrome (and other Chromium apps) to build their accessibility tree
            unsafe {
                let k = cfs("AXManualAccessibility");
                AXUIElementSetAttributeValue(a.0, k.0, kCFBooleanTrue);
            }
            let wins = a.attr("AXWindows")?;
            let mut stack: Vec<(AxEl, usize)> = Vec::new();
            unsafe {
                if CFGetTypeID(wins.0) != CFArrayGetTypeID() {
                    return None;
                }
                for i in (0..CFArrayGetCount(wins.0)).rev() {
                    if let Some(w) = AxEl::borrow(CFArrayGetValueAtIndex(wins.0, i)) {
                        if w.flag("AXMinimized") != Some(true) {
                            stack.push((w, i as usize));
                        }
                    }
                }
            }
            let mut seen = 0usize;
            let mut window_title = String::new();
            let mut current_win = usize::MAX;
            while let Some((el, win)) = stack.pop() {
                seen += 1;
                if seen > NODE_LIMIT {
                    break;
                }
                if win != current_win {
                    current_win = win;
                    window_title = String::new();
                }
                let Some((role, words, kids)) = self.node(&el) else { continue };
                if role == "AXWindow" && window_title.is_empty() {
                    window_title = words.first().cloned().unwrap_or_default();
                }
                if hit(&role, &words) {
                    return Some((el, words, window_title));
                }
                if last_first {
                    stack.extend(kids.into_iter().map(|k| (k, win)));
                } else {
                    stack.extend(kids.into_iter().rev().map(|k| (k, win)));
                }
            }
            None
        }

        fn is_button(role: &str) -> bool {
            matches!(role, "AXButton" | "AXLink" | "AXMenuButton" | "AXPopUpButton")
        }

        /// Find a button whose name contains `name` in any visible app (front-most first).
        pub fn find_button(&self, name: &str) -> Option<Target> {
            let want = name.trim().to_lowercase();
            if want.is_empty() {
                return None;
            }
            for pid in app_pids() {
                let found = self.find_in(pid, false, |role, words| Self::is_button(role) && words.iter().any(|w| w.to_lowercase().contains(&want)));
                if let Some((el, words, title)) = found {
                    if let Some(rect) = rect_of(&el) {
                        let shown = words.into_iter().find(|w| w.to_lowercase().contains(&want)).unwrap_or_default();
                        return Some(Target { el, top: pid as isize, rect, name: shown, title });
                    }
                }
            }
            None
        }

        /// An enabled button in the same app whose name contains `name` (searched from the end).
        pub fn find_button_in(&self, top: isize, name: &str) -> Option<AxEl> {
            let want = name.trim().to_lowercase();
            let (el, _, _) = self.find_in(top as i32, true, |role, words| Self::is_button(role) && words.iter().any(|w| w.to_lowercase().contains(&want)))?;
            (el.flag("AXEnabled") != Some(false) && rect_of(&el).is_some()).then_some(el)
        }

        /// The first of `texts` that shows up anywhere in the app, with the full text found.
        pub fn find_text(&self, top: isize, texts: &[String]) -> Option<(String, String)> {
            let wants: Vec<(String, String)> = texts.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).map(|t| (t.to_string(), t.to_lowercase())).collect();
            if wants.is_empty() {
                return None;
            }
            let mut got: Option<(String, String)> = None;
            self.find_in(top as i32, true, |_, words| {
                for w in words {
                    let low = w.to_lowercase();
                    if let Some((t, _)) = wants.iter().find(|(_, l)| low.contains(l.as_str())) {
                        got = Some((t.clone(), w.clone()));
                        return true;
                    }
                }
                false
            })?;
            got
        }
    }

    /// Press a button without moving the mouse.
    pub fn press(el: &AxEl) -> Result<(), String> {
        let a = cfs("AXPress");
        match unsafe { AXUIElementPerformAction(el.0, a.0) } {
            0 => Ok(()),
            e => Err(format!("couldn't press it (Accessibility error {e})")),
        }
    }

    pub fn alive(top: isize) -> bool {
        app(top as i32).and_then(|a| a.text("AXRole")).is_some()
    }

    pub fn is_foreground(top: isize) -> bool {
        let Some(sys) = AxEl::own(unsafe { AXUIElementCreateSystemWide() }) else { return false };
        let Some(f) = sys.attr("AXFocusedApplication") else { return false };
        let Some(fa) = AxEl::borrow(f.0) else { return false };
        fa.pid() == Some(top as i32)
    }

    /// Is the screen point really showing this app (not covered by another window)?
    pub fn point_on(top: isize, x: i32, y: i32) -> bool {
        let Some(sys) = AxEl::own(unsafe { AXUIElementCreateSystemWide() }) else { return false };
        let mut out: Ref = std::ptr::null();
        if unsafe { AXUIElementCopyElementAtPosition(sys.0, x as f32, y as f32, &mut out) } != 0 {
            return false;
        }
        AxEl::own(out).and_then(|e| e.pid()) == Some(top as i32)
    }

    /// Press Return in that app even when it isn't the front app.
    pub fn post_enter(top: isize) {
        unsafe {
            for down in [true, false] {
                let ev = Cf(CGEventCreateKeyboardEvent(std::ptr::null(), 36, down));
                if !ev.0.is_null() {
                    CGEventPostToPid(top as i32, ev.0);
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    //! Other systems: not available.
    pub struct Target {
        pub el: (),
        pub top: isize,
        pub rect: (i32, i32, i32, i32),
        pub name: String,
        pub title: String,
    }
    pub struct Uia;
    pub const UNSUPPORTED: &str = "Watching a button by name works on Windows and Mac. Use Picture anywhere on this computer.";
    impl Uia {
        pub fn new() -> Result<Uia, String> {
            Err(UNSUPPORTED.into())
        }
        pub fn find_button(&self, _name: &str) -> Option<Target> {
            None
        }
        pub fn find_button_in(&self, _top: isize, _name: &str) -> Option<()> {
            None
        }
        pub fn find_text(&self, _top: isize, _texts: &[String]) -> Option<(String, String)> {
            None
        }
    }
    pub fn rect_of(_el: &()) -> Option<(i32, i32, i32, i32)> {
        None
    }
    pub fn press(_el: &()) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub fn alive(_top: isize) -> bool {
        false
    }
    pub fn is_foreground(_top: isize) -> bool {
        false
    }
    pub fn point_on(_top: isize, _x: i32, _y: i32) -> bool {
        false
    }
    pub fn post_enter(_top: isize) {}
    #[allow(dead_code)]
    pub fn title_of(_top: isize) -> String {
        String::new()
    }
}

pub use imp::*;

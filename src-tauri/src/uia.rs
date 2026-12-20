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

#[cfg(not(target_os = "windows"))]
mod imp {
    //! Other systems: not available yet (macOS would use its Accessibility API).
    pub struct Target {
        pub el: (),
        pub top: isize,
        pub rect: (i32, i32, i32, i32),
        pub name: String,
        pub title: String,
    }
    pub struct Uia;
    pub const UNSUPPORTED: &str = "Watching a button by name works on Windows for now. Use Picture anywhere on this computer.";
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

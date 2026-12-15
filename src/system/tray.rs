use crate::{
    error::{Error, Result},
    system::native::wide,
};
use std::{cell::RefCell, io, ptr, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE,
            NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CREATESTRUCTW, CreateIcon, CreatePopupMenu, CreateWindowExW,
            DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, GWLP_USERDATA, GetCursorPos,
            GetWindowLongPtrW, HICON, HMENU, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
            PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
            SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
            WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NCCREATE, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        },
    },
};

const TRAY_MESSAGE: u32 = WM_APP + 21;
const ID: u32 = 1;
const CLASS: &str = "ZapretManager.NativeTray";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Item {
    Action {
        text: String,
        key: String,
        enabled: bool,
    },
    Submenu {
        text: String,
        items: Vec<Item>,
    },
    Separator,
}

pub struct Tray {
    window: HWND,
    state: Rc<RefCell<State>>,
}

struct State {
    taskbar_message: u32,
    title: String,
    tone: i32,
    icon: HICON,
    menu: Vec<Item>,
    invoke: Rc<dyn Fn(&str)>,
}

impl Tray {
    pub fn new(invoke: impl Fn(&str) + 'static) -> Result<Self> {
        let name = wide(CLASS);
        let module = unsafe { GetModuleHandleW(ptr::null()) };
        let class = WNDCLASSW {
            hInstance: module,
            lpszClassName: name.as_ptr(),
            lpfnWndProc: Some(dispatch),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let state = Rc::new(RefCell::new(State {
            taskbar_message: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
            title: "Zapret Manager".into(),
            tone: 0,
            icon: icon(0)?,
            menu: Vec::new(),
            invoke: Rc::new(invoke),
        }));
        let window = unsafe {
            CreateWindowExW(
                0,
                name.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                module,
                Rc::as_ptr(&state).cast_mut().cast(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let tray = Self { window, state };
        if !register(window, &tray.state) {
            return Err(Error::invalid("Windows notification area was unavailable"));
        }
        Ok(tray)
    }

    pub fn update(&mut self, title: String, tone: i32, menu: Vec<Item>) {
        let mut state = self.state.borrow_mut();
        state.menu = menu;
        if state.title == title && state.tone == tone {
            return;
        }
        if state.tone != tone
            && let Ok(replacement) = icon(tone)
        {
            unsafe { DestroyIcon(state.icon) };
            state.icon = replacement;
            state.tone = tone;
        }
        state.title = title;
        let mut data = info(self.window);
        data.uFlags = NIF_TIP | NIF_ICON;
        data.hIcon = state.icon;
        copy_wide(&mut data.szTip, &state.title);
        drop(state);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    pub fn notify(&self, message: &str, error: bool) {
        let mut data = info(self.window);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        copy_wide(&mut data.szInfo, message);
        copy_wide(&mut data.szInfoTitle, "Zapret Manager");
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.icon) };
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &info(self.window));
            DestroyWindow(self.window);
        }
    }
}

fn info(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ID,
        ..Default::default()
    }
}

fn register(window: HWND, state: &RefCell<State>) -> bool {
    let state = state.borrow();
    let mut data = info(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY_MESSAGE;
    data.hIcon = state.icon;
    copy_wide(&mut data.szTip, &state.title);
    drop(state);
    unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 }
}

fn copy_wide<const N: usize>(output: &mut [u16; N], value: &str) {
    let data: Vec<_> = value.encode_utf16().take(N - 1).collect();
    let len = if data
        .last()
        .is_some_and(|value| (0xd800..=0xdbff).contains(value))
    {
        data.len() - 1
    } else {
        data.len()
    };
    output[..len].copy_from_slice(&data[..len]);
}

pub fn pixels(size: usize, tone: i32) -> Vec<[u8; 4]> {
    let rgb = match tone {
        1 => [52, 211, 153],
        2 => [243, 196, 92],
        3 => [251, 132, 144],
        4 => [128, 171, 255],
        _ => [161, 174, 193],
    };
    let mut pixels = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / size as f32;
            let v = (y as f32 + 0.5) / size as f32;
            let rounded = ((u - 0.5).abs() - 0.30)
                .max(0.0)
                .hypot(((v - 0.5).abs() - 0.30).max(0.0));
            let alpha = (255.0 * ((0.19 - rounded) * size as f32 + 0.5).clamp(0.0, 1.0)) as u8;
            let horizontal = ((0.26..0.35).contains(&v) || (0.65..0.74).contains(&v))
                && (0.28..0.72).contains(&u);
            let diagonal = (0.32..0.68).contains(&v) && (u - (0.91 - 0.82 * v)).abs() < 0.065;
            let color = if horizontal || diagonal {
                rgb
            } else {
                [15, 29, 30]
            };
            pixels.push([color[0], color[1], color[2], alpha]);
        }
    }
    pixels
}

fn icon(tone: i32) -> Result<HICON> {
    let size = 32;
    let pixels = pixels(size, tone);
    let mut bgra = Vec::new();
    for row in pixels.chunks_exact(size).rev() {
        for [r, g, b, a] in row {
            bgra.extend([*b, *g, *r, *a]);
        }
    }
    let mask = [0u8; 128];
    let icon = unsafe {
        CreateIcon(
            GetModuleHandleW(ptr::null()),
            size as i32,
            size as i32,
            1,
            32,
            mask.as_ptr(),
            bgra.as_ptr(),
        )
    };
    if icon.is_null() {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(icon)
    }
}

unsafe extern "system" fn dispatch(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize) };
    }
    let state =
        unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<State>).as_ref() };
    if let Some(state) = state {
        if message == state.borrow().taskbar_message && message != WM_NULL {
            register(window, state);
            return 0;
        }
        if message == TRAY_MESSAGE {
            match lparam as u32 {
                WM_LBUTTONDBLCLK => {
                    let invoke = state.borrow().invoke.clone();
                    invoke("open");
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let (items, invoke) = {
                        let state = state.borrow();
                        (state.menu.clone(), state.invoke.clone())
                    };
                    context(window, &items, &*invoke);
                }
                _ => {}
            }
            return 0;
        }
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn context(window: HWND, items: &[Item], invoke: &dyn Fn(&str)) {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let mut keys = Vec::new();
    append(menu, items, &mut keys);
    let mut position = POINT::default();
    let selected = unsafe {
        GetCursorPos(&mut position);
        SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            position.x,
            position.y,
            0,
            window,
            ptr::null(),
        );
        DestroyMenu(menu);
        PostMessageW(window, WM_NULL, 0, 0);
        selected
    };
    if selected > 0
        && let Some(key) = keys.get((selected - 1) as usize)
    {
        invoke(key);
    }
}

fn append<'a>(menu: HMENU, items: &'a [Item], keys: &mut Vec<&'a str>) {
    for item in items {
        match item {
            Item::Action { text, key, enabled } => {
                keys.push(key);
                let flags = MF_STRING | if *enabled { 0 } else { MF_GRAYED };
                unsafe { AppendMenuW(menu, flags, keys.len(), wide(text).as_ptr()) };
            }
            Item::Submenu { text, items } => {
                let submenu = unsafe { CreatePopupMenu() };
                if !submenu.is_null() {
                    append(submenu, items, keys);
                    if unsafe { AppendMenuW(menu, MF_POPUP, submenu as usize, wide(text).as_ptr()) }
                        == 0
                    {
                        unsafe { DestroyMenu(submenu) };
                    }
                }
            }
            Item::Separator => {
                unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null()) };
            }
        }
    }
}

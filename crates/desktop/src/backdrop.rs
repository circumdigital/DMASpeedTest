use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{ffi::c_void, io, mem};
use windows_sys::Win32::Foundation::HWND;

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    color: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionAttribute {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

pub fn apply(window: &gpui::Window) -> io::Result<()> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::other("Expected a Windows window handle"));
    };
    // Apply acrylic directly. GPUI 0.3.10 can skip its accent call when
    // its Windows version query fails. The root view supplies the dark tint.
    let mut policy = AccentPolicy {
        state: 4, // ACCENT_ENABLE_ACRYLICBLURBEHIND
        flags: 0,
        color: 0x01000000,
        animation: 0,
    };
    let mut attribute = CompositionAttribute {
        attribute: 19, // WCA_ACCENT_POLICY
        data: (&mut policy as *mut AccentPolicy).cast(),
        size: mem::size_of::<AccentPolicy>(),
    };
    let library = unsafe { libloading::Library::new("user32.dll") }.map_err(io::Error::other)?;
    let apply: libloading::Symbol<
        unsafe extern "system" fn(HWND, *mut CompositionAttribute) -> i32,
    > = unsafe { library.get(b"SetWindowCompositionAttribute\0") }.map_err(io::Error::other)?;
    if unsafe { apply(handle.hwnd.get() as HWND, &mut attribute) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

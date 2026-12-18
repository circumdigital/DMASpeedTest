use super::{Algorithm, Device, PAGE_SIZE, Range};
use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
};
use std::{
    ffi::{c_char, c_void},
    path::Path,
    ptr, slice,
};

type Handle = *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
struct Config {
    version: u32,
    verbosity: u32,
    device: [c_char; 260],
    remote: [c_char; 260],
    printf: *mut c_void,
    max_address: u64,
    flags: [i32; 4],
    device_name: [c_char; 260],
}

#[repr(C)]
struct Scatter {
    version: u32,
    success: i32,
    address: u64,
    data: *mut u8,
    size: u32,
    stack_index: u32,
    stack: [u64; 12],
}

#[repr(C)]
struct MapEntry {
    address: u64,
    size: u64,
    remap: u64,
}

struct Allocation<T>(*mut T, Free);
impl<T> Drop for Allocation<T> {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0.cast()) }
    }
}

type Command = unsafe extern "C" fn(Handle, u64, u32, *const u8, *mut *mut u8, *mut u32) -> i32;
type AllocScatter = unsafe extern "C" fn(u32, *mut *mut *mut Scatter) -> i32;

pub(super) struct Leech {
    handle: Handle,
    scatter_buffer: Option<(usize, Allocation<*mut Scatter>)>,
    close: unsafe extern "C" fn(Handle),
    free: Free,
    command: Command,
    read: unsafe extern "C" fn(Handle, u64, u32, *mut u8) -> i32,
    alloc_scatter: AllocScatter,
    read_scatter: unsafe extern "C" fn(Handle, u32, *mut *mut Scatter),
    set_option: unsafe extern "C" fn(Handle, u64, u64) -> i32,
    default_algorithm: [u64; 2],
    _library: Library,
}

impl Leech {
    pub(super) fn open(path: &Path, algorithm: Algorithm) -> Result<Self, String> {
        let path = path
            .canonicalize()
            .map_err(|e| format!("DLL not found: {} ({e})", path.display()))?;
        // Use an explicit DLL path and search its directory for companion vendor DLLs.
        let library = unsafe {
            Library::load_with_flags(
                &path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        }
        .map_err(|e| format!("Unable to load {} ({e})", path.display()))?;
        unsafe fn symbol<T: Copy>(dll: &Library, name: &str) -> Result<T, String> {
            unsafe { dll.get::<T>(name.as_bytes()) }
                .map(|value| *value)
                .map_err(|e| format!("Missing export {name} ({e})"))
        }
        unsafe {
            let create: unsafe extern "C" fn(*mut Config) -> Handle = symbol(&library, "LcCreate")?;
            let set_option: unsafe extern "C" fn(Handle, u64, u64) -> i32 =
                symbol(&library, "LcSetOption")?;
            let mut device = Self {
                handle: ptr::null_mut(),
                scatter_buffer: None,
                close: symbol(&library, "LcClose")?,
                free: symbol(&library, "LcMemFree")?,
                command: symbol(&library, "LcCommand")?,
                read: symbol(&library, "LcRead")?,
                alloc_scatter: symbol(&library, "LcAllocScatter1")?,
                read_scatter: symbol(&library, "LcReadScatter")?,
                set_option,
                default_algorithm: [0, 0],
                _library: library,
            };
            let mut config: Config = std::mem::zeroed();
            config.version = 0xc0fd_0002;
            for (out, byte) in config.device.iter_mut().zip(b"fpga") {
                *out = *byte as c_char;
            }
            device.handle = create(&mut config);
            if device.handle.is_null() {
                return Err("DMA initialization failed".into());
            }
            if let Ok(get_option) = symbol::<unsafe extern "C" fn(Handle, u64, *mut u64) -> i32>(
                &device._library,
                "LcGetOption",
            ) {
                for (option, value) in ALGORITHM_OPTIONS
                    .into_iter()
                    .zip(&mut device.default_algorithm)
                {
                    get_option(device.handle, option, value);
                }
            }
            if !matches!(algorithm, Algorithm::Auto) {
                device.set_algorithm(algorithm)?;
            }
            Ok(device)
        }
    }

    pub(super) fn existing_device(&self) -> String {
        format!("existing://0x{:x}", self.handle as usize)
    }

    pub(super) fn set_algorithm(&mut self, algorithm: Algorithm) -> Result<(), String> {
        let values = match algorithm {
            Algorithm::Auto => self.default_algorithm,
            Algorithm::AsyncNormal => [0, 0],
            Algorithm::AsyncTiny => [0, 1],
            Algorithm::OldNormal => [1, 0],
            Algorithm::OldTiny => [1, 1],
        };
        for (option, value) in ALGORITHM_OPTIONS.into_iter().zip(values) {
            if unsafe { (self.set_option)(self.handle, option, value) } == 0 {
                return Err(format!(
                    "Unable to set FPGA algorithm {}",
                    algorithm.label()
                ));
            }
        }
        Ok(())
    }
}

const ALGORITHM_OPTIONS: [u64; 2] = [0x0300_0085_0000_0000, 0x0300_0084_0000_0000];

impl Device for Leech {
    fn ranges(&mut self) -> Result<Vec<Range>, String> {
        let mut data = ptr::null_mut();
        let mut bytes = 0;
        // LC_CMD_MEMMAP_GET_STRUCT returns an array owned by LeechCore.
        let result = unsafe {
            (self.command)(
                self.handle,
                0x4000_0400_0000_0000,
                0,
                ptr::null(),
                &mut data,
                &mut bytes,
            )
        };
        if data.is_null() {
            return Err("Failed to retrieve Physical Memory Map".into());
        }
        let data = Allocation(data.cast::<MapEntry>(), self.free);
        if result == 0
            || bytes == 0
            || !(bytes as usize).is_multiple_of(size_of::<MapEntry>())
            || !data.0.is_aligned()
        {
            return Err("Physical Memory Map is empty or invalid".into());
        }
        let entries =
            unsafe { slice::from_raw_parts(data.0, bytes as usize / size_of::<MapEntry>()) };
        let mut ranges = Vec::new();
        for entry in entries {
            let first = entry
                .address
                .checked_add(PAGE_SIZE - 1)
                .ok_or("Memory address overflow")?
                & !(PAGE_SIZE - 1);
            let end = entry
                .address
                .checked_add(entry.size)
                .ok_or("Memory range overflow")?;
            let pages = end.saturating_sub(first) / PAGE_SIZE;
            if pages > 0 {
                ranges.push(Range { first, pages });
            }
        }
        Ok(ranges)
    }

    fn read(&mut self, address: u64, output: &mut [u8; PAGE_SIZE as usize]) -> bool {
        unsafe {
            (self.read)(
                self.handle,
                address,
                output.len() as u32,
                output.as_mut_ptr(),
            ) != 0
        }
    }

    fn scatter(&mut self, addresses: &[u64]) -> Result<u64, String> {
        let count = addresses.len();
        if self
            .scatter_buffer
            .as_ref()
            .is_none_or(|(capacity, _)| *capacity < count)
        {
            let mut data = ptr::null_mut();
            let ok = unsafe { (self.alloc_scatter)(count as u32, &mut data) };
            if data.is_null() {
                return Err("LcAllocScatter1 FAILED".into());
            }
            let allocation = Allocation(data, self.free);
            if ok == 0 {
                return Err("LcAllocScatter1 FAILED".into());
            }
            self.scatter_buffer = Some((count, allocation));
        }
        let data = self.scatter_buffer.as_ref().expect("buffer allocated").1.0;
        // Each slot points to a page descriptor and buffer initialized by LcAllocScatter1.
        let entries = unsafe { slice::from_raw_parts(data, count) };
        for (&entry, &address) in entries.iter().zip(addresses) {
            unsafe {
                (*entry).address = address;
                (*entry).success = 0;
            }
        }
        unsafe { (self.read_scatter)(self.handle, count as u32, data) };
        Ok(entries
            .iter()
            .filter(|&&entry| unsafe { (*entry).success != 0 })
            .count() as u64)
    }
}

impl Drop for Leech {
    fn drop(&mut self) {
        self.scatter_buffer.take();
        if !self.handle.is_null() {
            unsafe { (self.close)(self.handle) }
        }
    }
}

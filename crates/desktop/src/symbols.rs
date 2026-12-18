use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
};
use reqwest::{StatusCode, blocking::Client, header};
use std::{
    ffi::{CString, c_char, c_void},
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

const PDB: &str = "ntkrnlmp.pdb";
const MSF: &[u8] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0";
const MAX_PDB: u64 = 128 * 1024 * 1024;
type Handle = *mut c_void;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Session(Handle, unsafe extern "C" fn(Handle));
impl Drop for Session {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

pub enum Progress {
    Starting,
    Downloading { received: u64, total: Option<u64> },
    Saving,
}

pub fn prepare(key: &str, progress: impl Fn(Progress) + Sync) -> Result<bool> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or("Executable directory unavailable")?
        .join("Symbols")
        .join(PDB)
        .join(key);
    let destination = dir.join(PDB);
    if valid_header(&destination) {
        return Ok(false);
    }
    progress(Progress::Starting);
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()?;
    let url = format!("https://msdl.microsoft.com/download/symbols/{PDB}/{key}/{PDB}");
    let response = client
        .get(&url)
        .header(header::RANGE, "bytes=0-0")
        .send()?
        .error_for_status()?;
    fs::create_dir_all(&dir)?;
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    let (copied, length) = if response.status() == StatusCode::PARTIAL_CONTENT {
        let length = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("bytes 0-0/"))
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|length| (4096..=MAX_PDB).contains(length))
            .ok_or("Invalid PDB Content-Range")?;
        drop(response);
        let copied = download_ranges(&client, &url, length, staged.as_file_mut(), &progress)?;
        (copied, Some(length))
    } else {
        let length = response.content_length();
        (
            copy_with_progress(
                response.take(MAX_PDB + 1),
                staged.as_file_mut(),
                |received| {
                    progress(Progress::Downloading {
                        received,
                        total: length,
                    });
                },
            )?,
            length,
        )
    };
    progress(Progress::Saving);
    staged.flush()?;
    if copied > MAX_PDB
        || length.is_some_and(|expected| expected != copied)
        || !valid_header(staged.path())
    {
        return Err("Invalid or incomplete symbol download".into());
    }
    staged.as_file().sync_all()?;
    staged.persist(destination)?;
    Ok(true)
}

fn copy_with_progress(
    mut input: impl Read,
    mut output: impl Write,
    progress: impl Fn(u64),
) -> io::Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut received = 0;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(received);
        }
        output.write_all(&buffer[..count])?;
        received += count as u64;
        progress(received);
    }
}

fn download_ranges(
    client: &Client,
    url: &str,
    size: u64,
    output: &mut fs::File,
    progress: &(impl Fn(Progress) + Sync),
) -> Result<u64> {
    let received = AtomicU64::new(0);
    thread::scope(|scope| {
        let mut workers = Vec::new();
        let chunk = size.div_ceil(8);
        for start in (0..size).step_by(chunk as usize) {
            let end = (start + chunk).min(size) - 1;
            let received = &received;
            workers.push(scope.spawn(move || {
                let high_water = AtomicU64::new(0);
                let report = |bytes| {
                    let previous = high_water.fetch_max(bytes, Ordering::Relaxed);
                    if bytes > previous {
                        let total_received =
                            received.fetch_add(bytes - previous, Ordering::Relaxed) + bytes
                                - previous;
                        progress(Progress::Downloading {
                            received: total_received,
                            total: Some(size),
                        });
                    }
                };
                let mut result = fetch_range(client, url, start, end, size, &report);
                for delay in [1, 3] {
                    if result.is_ok() {
                        break;
                    }
                    thread::sleep(Duration::from_secs(delay));
                    result = fetch_range(client, url, start, end, size, &report);
                }
                result
            }));
        }
        let mut copied = 0;
        for worker in workers {
            let bytes = worker
                .join()
                .map_err(|_| io::Error::other("PDB download worker stopped"))??;
            output.write_all(&bytes)?;
            copied += bytes.len() as u64;
        }
        Ok(copied)
    })
}

fn fetch_range(
    client: &Client,
    url: &str,
    start: u64,
    end: u64,
    size: u64,
    report: &impl Fn(u64),
) -> io::Result<Vec<u8>> {
    let response = client
        .get(url)
        .header(header::RANGE, format!("bytes={start}-{end}"))
        .send()
        .map_err(|error| io::Error::other(error.without_url()))?;
    let expected = format!("bytes {start}-{end}/{size}");
    if response.status() != StatusCode::PARTIAL_CONTENT
        || response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            != Some(expected.as_str())
    {
        return Err(io::Error::other("Unexpected PDB download segment"));
    }
    let length = end - start + 1;
    let mut bytes = Vec::with_capacity(length as usize);
    copy_with_progress(response.take(length + 1), &mut bytes, |received| {
        report(received.min(length))
    })?;
    if bytes.len() as u64 != length {
        return Err(io::Error::other("Incomplete PDB download segment"));
    }
    Ok(bytes)
}

fn valid_header(path: &Path) -> bool {
    let mut header = [0; 56];
    fs::File::open(path)
        .and_then(|mut file| {
            file.read_exact(&mut header)?;
            let block_size = u32::from_le_bytes(header[32..36].try_into().unwrap());
            let block_count = u32::from_le_bytes(header[40..44].try_into().unwrap());
            let length = file.metadata()?.len();
            Ok(&header[..32] == MSF
                && (4096..=MAX_PDB).contains(&length)
                && matches!(block_size, 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768)
                && u64::from(block_size) * u64::from(block_count) == length)
        })
        .unwrap_or(false)
}

pub fn kernel_key(path: &Path, existing_device: &str) -> Result<String> {
    let device = CString::new(existing_device)?;
    let library = unsafe {
        Library::load_with_flags(
            path.canonicalize()?,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )?
    };
    unsafe {
        let init = library.get::<unsafe extern "C" fn(u32, *const *const c_char) -> Handle>(
            b"VMMDLL_Initialize\0",
        )?;
        let close = *library.get::<unsafe extern "C" fn(Handle)>(b"VMMDLL_Close\0")?;
        let module = library.get::<unsafe extern "C" fn(Handle, u32, *const c_char) -> u64>(
            b"VMMDLL_ProcessGetModuleBaseU\0",
        )?;
        let directories =
            library.get::<unsafe extern "C" fn(Handle, u32, *const c_char, *mut [u32; 2]) -> i32>(
                b"VMMDLL_ProcessGetDirectoriesU\0",
            )?;
        let read = library.get::<unsafe extern "C" fn(Handle, u32, u64, *mut u8, u32) -> i32>(
            b"VMMDLL_MemRead\0",
        )?;
        let args = [
            c"",
            c"-device",
            device.as_c_str(),
            c"-disable-symbols",
            c"-norefresh",
            c"-waitinitialize",
        ]
        .map(|arg| arg.as_ptr());
        let handle = init(args.len() as u32, args.as_ptr());
        if handle.is_null() {
            return Err("Unable to initialize MemProcFS for symbol discovery".into());
        }
        let session = Session(handle, close);
        const SYSTEM_PID: u32 = 4;
        let name = c"ntoskrnl.exe";
        let base = module(session.0, SYSTEM_PID, name.as_ptr());
        let mut entries = [[0u32; 2]; 16];
        if base == 0 || directories(session.0, SYSTEM_PID, name.as_ptr(), entries.as_mut_ptr()) == 0
        {
            return Err("Unable to locate the target kernel debug directory".into());
        }
        let [rva, size] = entries[6];
        if rva == 0 || !(28..=16384).contains(&size) {
            return Err("Invalid target kernel debug directory".into());
        }
        let mut bytes = vec![0; size as usize];
        if read(
            session.0,
            SYSTEM_PID,
            base.checked_add(u64::from(rva))
                .ok_or("Invalid debug directory address")?,
            bytes.as_mut_ptr(),
            size,
        ) == 0
        {
            return Err("Unable to read the target kernel debug directory".into());
        }
        for entry in bytes.as_chunks::<28>().0 {
            let field = |index| u32::from_le_bytes(entry[index..index + 4].try_into().unwrap());
            let size = field(16);
            let rva = field(20);
            if field(12) != 2 || !(24..=4096).contains(&size) || rva == 0 {
                continue;
            }
            let mut codeview = vec![0; size as usize];
            if read(
                session.0,
                SYSTEM_PID,
                base.checked_add(u64::from(rva))
                    .ok_or("Invalid CodeView address")?,
                codeview.as_mut_ptr(),
                size,
            ) != 0
                && let Some(key) = codeview_key(&codeview)
            {
                return Ok(key);
            }
        }
    }
    Err("The target kernel does not advertise ntkrnlmp.pdb".into())
}

fn codeview_key(bytes: &[u8]) -> Option<String> {
    if bytes.get(..4)? != b"RSDS" {
        return None;
    }
    let name = std::str::from_utf8(bytes.get(24..)?.split(|&b| b == 0).next()?).ok()?;
    if !name.rsplit(['\\', '/']).next()?.eq_ignore_ascii_case(PDB) {
        return None;
    }
    let data1 = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let data2 = u16::from_le_bytes(bytes[8..10].try_into().ok()?);
    let data3 = u16::from_le_bytes(bytes[10..12].try_into().ok()?);
    let age = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
    let tail: String = bytes[12..20]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    Some(format!("{data1:08X}{data2:04X}{data3:04X}{tail}{age:X}"))
}

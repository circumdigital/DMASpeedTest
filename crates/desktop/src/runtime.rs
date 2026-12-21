use reqwest::{StatusCode, blocking::Client, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

const REPO: &str = "https://github.com/ufrisk/MemProcFS/releases/download/";
const API: &str = "https://api.github.com/repos/ufrisk/MemProcFS/releases/latest";
const APP_API: &str = "https://api.github.com/repos/circumdigital/DMASpeedTest/releases/latest";
const REQUIRED: &[&str] = &[
    "leechcore.dll",
    "leechcore_driver.dll",
    "vmm.dll",
    "FTD3XX.dll",
    "dbghelp.dll",
    "tinylz4.dll",
    "vcruntime140.dll",
];
const OPTIONAL: &[&str] = &[
    "FTD3XXWU.dll",
    "symsrv.dll",
    "vmmyara.dll",
    "LICENSE.txt",
    "license_dbghelp.txt",
    "license_info_all.txt",
    "license_lz4.txt",
    "license_vmmyara.txt",
    "redist_dbghelp.txt",
];
const MAX_ZIP: u64 = 128 * 1024 * 1024;
const MAX_FILE: u64 = 64 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub auto_update: bool,
    pub auto_app_update: bool,
    pub locale: crate::i18n::Locale,
}

#[derive(Clone, Debug)]
pub struct AppRelease {
    pub version: String,
    pub installer_url: String,
    pub size: u64,
    pub digest: String,
}

#[derive(Clone)]
pub struct Runtime {
    root: PathBuf,
    bundled: Option<PathBuf>,
}

pub struct Installed {
    pub dll: PathBuf,
    pub version: Option<String>,
    digest: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Current {
    directory: String,
    digest: String,
    version: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

#[derive(Debug)]
pub enum Progress {
    Checking,
    Downloading { received: u64, total: u64 },
    Installing,
}

impl Runtime {
    pub fn discover() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .ok_or_else(|| io::Error::other("Application directory could not be found"))?;
        let bundled = dir
            .ancestors()
            .find(|candidate| {
                candidate.join("Cargo.toml").is_file()
                    && candidate.join("crates/desktop/Cargo.toml").is_file()
            })
            .map(|workspace| workspace.join("lib"));
        Ok(Self {
            root: dir.join("lib"),
            bundled,
        })
    }

    pub fn submitted_score(&self) -> f64 {
        read_json(&self.root.join("leaderboard.json")).unwrap_or_default()
    }
    pub fn save_submitted_score(&self, score: f64) -> Result<()> {
        write_json(&self.root, "leaderboard.json", &score)
    }
    pub fn preferences(&self) -> Preferences {
        read_json(&self.root.join("settings.json")).unwrap_or_default()
    }

    pub fn save_preferences(&self, value: &Preferences) -> Result<()> {
        write_json(&self.root, "settings.json", value)
    }

    pub fn check_app_update(&self) -> Result<Option<AppRelease>> {
        let client = Client::builder()
            .user_agent(concat!("dma-speed-test/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .https_only(true)
            .build()?;
        let latest: serde_json::Value = client
            .get(APP_API)
            .header(header::ACCEPT, "application/vnd.github+json")
            .send()?
            .error_for_status()?
            .json()?;
        let version = latest["tag_name"]
            .as_str()
            .and_then(|tag| tag.strip_prefix('v'))
            .ok_or("Latest application release has no version tag")?;
        let current = semver::Version::parse(crate::APP_VERSION)?;
        let latest_version = semver::Version::parse(version)?;
        if latest_version <= current {
            return Ok(None);
        }
        let asset = latest["assets"]
            .as_array()
            .and_then(|assets| {
                assets.iter().find(|asset| {
                    asset["name"] == format!("dma-speed-test-v{version}-windows-x64-setup.exe")
                })
            })
            .ok_or("Latest release is missing its Windows x64 installer")?;
        let name = asset["name"].as_str().ok_or("Invalid installer name")?;
        let size = asset["size"].as_u64().ok_or("Invalid installer size")?;
        let browser_download_url = asset["browser_download_url"]
            .as_str()
            .ok_or("Invalid installer URL")?;
        let expected_url = format!(
            "https://github.com/circumdigital/DMASpeedTest/releases/download/v{version}/{name}"
        );
        if size == 0 || size > MAX_FILE || browser_download_url != expected_url {
            return Err("Unexpected installer URL or size".into());
        }
        let digest = asset["digest"]
            .as_str()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .filter(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or("Installer release asset has no valid SHA-256 digest")?
            .to_ascii_lowercase();
        Ok(Some(AppRelease {
            version: version.to_owned(),
            installer_url: browser_download_url.to_owned(),
            size,
            digest,
        }))
    }

    pub fn download_app_update(
        &self,
        release: &AppRelease,
        progress: impl Fn(u64, u64) + Sync + Send,
    ) -> Result<PathBuf> {
        let client = Client::builder()
            .user_agent(concat!("dma-speed-test/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .https_only(true)
            .build()?;
        let received = AtomicU64::new(0);
        let parallel = thread::scope(|scope| {
            let chunk = release.size.div_ceil(4);
            let mut workers = Vec::new();
            for start in (0..release.size).step_by(chunk as usize) {
                let end = (start + chunk).min(release.size) - 1;
                let received = &received;
                let url = &release.installer_url;
                let client = client.clone();
                let progress = &progress;
                workers.push(scope.spawn(move || -> Result<Vec<u8>> {
                    let response = client
                        .get(url)
                        .header(header::RANGE, format!("bytes={start}-{end}"))
                        .send()?;
                    let expected = format!("bytes {start}-{end}/{}", release.size);
                    if response.status() != StatusCode::PARTIAL_CONTENT
                        || response
                            .headers()
                            .get(header::CONTENT_RANGE)
                            .and_then(|value| value.to_str().ok())
                            != Some(&expected)
                    {
                        return Err("Installer server did not honor byte ranges".into());
                    }
                    read_app_chunk(response, end - start + 1, release.size, received, &progress)
                }));
            }
            let mut parts = Vec::new();
            for worker in workers {
                parts.push(
                    worker
                        .join()
                        .map_err(|_| "Installer download worker failed")??,
                );
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(parts.concat())
        })?;
        if format!("{:x}", Sha256::digest(&parallel)) != release.digest {
            return Err("Downloaded application installer failed SHA-256 verification".into());
        }
        fs::create_dir_all(&self.root)?;
        let path = self
            .root
            .join(format!("dma-speed-test-v{}-setup.exe", release.version));
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&parallel)?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
        Ok(path)
    }

    pub fn installed(&self) -> Option<Installed> {
        if let Ok(current) = read_json::<Current>(&self.root.join("current.json"))
            && current.directory.starts_with("memprocfs-")
            && current
                .directory
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            let dir = self.root.join(&current.directory);
            if complete(&dir) {
                return Some(Installed {
                    dll: dir.join("leechcore.dll"),
                    version: Some(current.version),
                    digest: Some(current.digest),
                });
            }
        }
        [
            &self.root,
            self.root.parent()?,
            self.bundled.as_deref().unwrap_or(&self.root),
        ]
        .into_iter()
        .find(|dir| complete(dir))
        .map(|dir| Installed {
            dll: dir.join("leechcore.dll"),
            version: None,
            digest: None,
        })
    }

    pub fn update(&self, progress: impl Fn(Progress) + Sync) -> Result<Installed> {
        progress(Progress::Checking);
        let client = Client::builder()
            .user_agent(concat!("dma-speed-test/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .https_only(true)
            .build()?;
        let release = latest_release(&client)?;
        let asset = release
            .assets
            .iter()
            .find(|asset| {
                asset.name.starts_with("MemProcFS_files_and_binaries_v")
                    && asset.name.contains("-win_x64-")
                    && asset.name.ends_with(".zip")
            })
            .or_else(|| {
                release
                    .assets
                    .iter()
                    .find(|asset| asset.name == "MemProcFS_files_and_binaries-win_x64-latest.zip")
            })
            .ok_or("The release is missing a Windows x64 ZIP")?;
        let digest = asset
            .digest
            .as_deref()
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("The release archive has no valid SHA-256 digest")?
            .to_ascii_lowercase();
        let expected_url = format!("{REPO}{}/{}", release.tag_name, asset.name);
        if asset.browser_download_url != expected_url || asset.size == 0 || asset.size > MAX_ZIP {
            return Err("Unexpected release archive URL or size".into());
        }
        if let Some(installed) = self.installed()
            && installed.digest.as_deref() == Some(&digest)
        {
            return Ok(installed);
        }
        let bytes = download(&client, asset, &progress)?;
        if format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err("MemProcFS archive failed SHA-256 verification".into());
        }
        progress(Progress::Installing);
        fs::create_dir_all(&self.root)?;
        let stage = tempfile::Builder::new()
            .prefix("memprocfs-")
            .tempdir_in(&self.root)?;
        extract(bytes, stage.path())?;
        let version = asset
            .name
            .strip_prefix("MemProcFS_files_and_binaries_")
            .and_then(|name| name.split_once("-win_x64-"))
            .map(|(version, _)| version.to_owned())
            .unwrap_or(release.tag_name);
        let directory = stage
            .path()
            .file_name()
            .ok_or("Invalid DLL directory")?
            .to_string_lossy()
            .into_owned();
        write_json(
            &self.root,
            "current.json",
            &Current {
                directory,
                digest: digest.clone(),
                version: version.clone(),
            },
        )?;
        let dll = stage.keep().join("leechcore.dll");
        Ok(Installed {
            dll,
            version: Some(version),
            digest: Some(digest),
        })
    }
}

fn latest_release(client: &Client) -> Result<Release> {
    let response = client
        .get(API)
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()?;
    if !matches!(
        response.status(),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    ) {
        return Ok(response.error_for_status()?.json()?);
    }
    let base = "https://github.com/ufrisk/MemProcFS/releases/";
    let latest = client
        .get(format!("{base}latest"))
        .send()?
        .error_for_status()?;
    let tag = latest
        .url()
        .as_str()
        .strip_prefix(&format!("{base}tag/"))
        .filter(|tag| {
            !tag.is_empty()
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        })
        .ok_or("Unable to identify the latest release")?
        .to_owned();
    let html = client
        .get(format!("{base}expanded_assets/{tag}"))
        .send()?
        .error_for_status()?
        .text()?;
    let prefix = format!(r#"href="/ufrisk/MemProcFS/releases/download/{tag}/"#);
    let mut assets = Vec::new();
    for item in html.split("</li>") {
        let Some((_, tail)) = item.split_once(&prefix) else {
            continue;
        };
        let Some((name, _)) = tail.split_once('"') else {
            continue;
        };
        if !(name.ends_with(".zip")
            && name.contains("win_x64")
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')))
        {
            continue;
        }
        let Some((_, hash)) = item.split_once("sha256:") else {
            continue;
        };
        let digest: String = hash.chars().take_while(char::is_ascii_hexdigit).collect();
        if digest.len() != 64 {
            continue;
        }
        let browser_download_url = format!("{REPO}{tag}/{name}");
        let probe = client
            .get(&browser_download_url)
            .header(header::RANGE, "bytes=0-0")
            .send()?
            .error_for_status()?;
        let size = if probe.status() == StatusCode::PARTIAL_CONTENT {
            probe
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("bytes 0-0/"))
                .and_then(|size| size.parse().ok())
        } else {
            probe.content_length()
        }
        .ok_or("The release ZIP has no file size")?;
        assets.push(Asset {
            name: name.into(),
            size,
            digest: Some(format!("sha256:{digest}")),
            browser_download_url,
        });
    }
    Ok(Release {
        tag_name: tag,
        assets,
    })
}

fn complete(dir: &Path) -> bool {
    REQUIRED
        .iter()
        .all(|name| fs::metadata(dir.join(name)).is_ok_and(|file| file.is_file() && file.len() > 0))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(fs::File::open(path)?)?)
}

fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), value)?;
    temp.as_file_mut().sync_all()?;
    temp.persist(dir.join(name))?;
    Ok(())
}

fn download(
    client: &Client,
    asset: &Asset,
    progress: &(impl Fn(Progress) + Sync),
) -> Result<Vec<u8>> {
    let total = asset.size;
    let url = &asset.browser_download_url;
    let received = AtomicU64::new(0);
    let parallel = thread::scope(|scope| {
        let mut workers = Vec::new();
        let chunk = total.div_ceil(4);
        for start in (0..total).step_by(chunk as usize) {
            let received = &received;
            let end = (start + chunk).min(total) - 1;
            workers.push(scope.spawn(move || -> Result<Vec<u8>> {
                let response = client
                    .get(url)
                    .header(header::RANGE, format!("bytes={start}-{end}"))
                    .send()?;
                let expected = format!("bytes {start}-{end}/{total}");
                if response.status() != StatusCode::PARTIAL_CONTENT
                    || response
                        .headers()
                        .get(header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok())
                        != Some(&expected)
                {
                    return Err("The server did not return the requested byte range".into());
                }
                read_body(response, end - start + 1, total, received, progress)
            }));
        }
        let mut parts = Vec::new();
        let mut failed = false;
        for worker in workers {
            match worker.join() {
                Ok(Ok(part)) => parts.push(part),
                _ => failed = true,
            }
        }
        (!failed).then(|| parts.concat())
    });
    if let Some(bytes) = parallel {
        return Ok(bytes);
    }
    received.store(0, Ordering::Relaxed);
    progress(Progress::Downloading { received: 0, total });
    let response = client.get(url).send()?.error_for_status()?;
    read_body(response, total, total, &received, progress)
}

fn read_body(
    mut response: impl Read,
    length: u64,
    total: u64,
    received: &AtomicU64,
    progress: &impl Fn(Progress),
) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(length as usize);
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = response.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if bytes.len() as u64 + read as u64 > length {
            return Err("The download exceeded the expected size".into());
        }
        bytes.extend_from_slice(&buffer[..read]);
        let done = received.fetch_add(read as u64, Ordering::Relaxed) + read as u64;
        progress(Progress::Downloading {
            received: done,
            total,
        });
    }
    if bytes.len() as u64 != length {
        return Err("The download is incomplete".into());
    }
    Ok(bytes)
}

fn read_app_chunk(
    mut response: impl Read,
    length: u64,
    total: u64,
    received: &AtomicU64,
    progress: &impl Fn(u64, u64),
) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(length as usize);
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = response.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if bytes.len() as u64 + read as u64 > length {
            return Err("Installer download exceeded its expected range".into());
        }
        bytes.extend_from_slice(&buffer[..read]);
        let downloaded = received.fetch_add(read as u64, Ordering::Relaxed) + read as u64;
        progress(downloaded, total);
    }
    if bytes.len() as u64 != length {
        return Err("Installer download is incomplete".into());
    }
    Ok(bytes)
}

fn extract(bytes: Vec<u8>, path: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        if !entry.is_file() {
            continue;
        }
        let Some(name) = entry
            .enclosed_name()
            .and_then(|path| path.file_name()?.to_str().map(str::to_owned))
        else {
            continue;
        };
        let Some(&allowed) = REQUIRED
            .iter()
            .chain(OPTIONAL)
            .find(|allowed| name.eq_ignore_ascii_case(allowed))
        else {
            continue;
        };
        if entry.size() > MAX_FILE {
            return Err(format!("{allowed} exceeds the size limit").into());
        }
        let expected = entry.size();
        let mut target = fs::File::create_new(path.join(allowed))?;
        if io::copy(&mut entry.by_ref().take(MAX_FILE + 1), &mut target)? != expected {
            return Err(format!("{allowed} has an unexpected extracted size").into());
        }
        target.flush()?;
    }
    if !complete(path) {
        return Err("The ZIP is missing required DLLs".into());
    }
    Ok(())
}

//! All Win32 / IOCTL wrappers. `unsafe` is contained in this module.

use anyhow::{Context, Result};
use std::ffi::{c_void, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::Duration;
use std::{io, mem, ptr, thread};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, GetVolumePathNamesForVolumeNameW, FILE_FLAG_NO_BUFFERING,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::DeviceIoControl;

// CTL_CODE('V', 0, METHOD_BUFFERED, FILE_ANY_ACCESS); not exported by windows-sys 0.59.
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

// CTL_CODE(IOCTL_DISK_BASE = 7, 0x0040, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)
const IOCTL_DISK_DELETE_DRIVE_LAYOUT: u32 = 0x0007_C100;

pub const BUS_USB: u32 = 7;
const MAX_DISKS: u32 = 64;
const SHARE_RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub number: u32,
    pub model: String,
    pub bus: u32,
    pub size: u64,
    pub removable: bool,
    /// Drive letters like "E:".
    pub letters: Vec<String>,
    pub is_system: bool,
}

impl DiskInfo {
    pub fn bus_name(&self) -> &'static str {
        match self.bus {
            1 => "SCSI",
            2 => "ATAPI",
            3 => "ATA",
            4 => "1394",
            5 => "SSA",
            6 => "Fibre",
            7 => "USB",
            8 => "RAID",
            9 => "iSCSI",
            10 => "SAS",
            11 => "SATA",
            12 => "SD",
            13 => "MMC",
            14 => "Virtual",
            15 => "FileVirt",
            16 => "Spaces",
            17 => "NVMe",
            18 => "SCM",
            19 => "UFS",
            _ => "Unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Volume {
    /// `\\?\Volume{GUID}\` (with trailing backslash).
    pub guid_path: String,
    /// Drive letters like "E:".
    pub letters: Vec<String>,
    /// Physical disk numbers that hold extents of this volume.
    pub disks: Vec<u32>,
}

// ---------------------------------------------------------------- helpers

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .unwrap_or(0)
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    b.get(off..off + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
        .unwrap_or(0)
}

fn cstr_at(b: &[u8], off: usize) -> String {
    if off == 0 || off >= b.len() {
        return String::new();
    }
    let rest = &b[off..];
    let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).trim().to_string()
}

/// Thin safe wrapper over DeviceIoControl (synchronous handles only).
fn ioctl(file: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<u32> {
    let mut returned: u32 = 0;
    let (in_ptr, in_len) = if input.is_empty() {
        (ptr::null(), 0)
    } else {
        (input.as_ptr() as *const c_void, input.len() as u32)
    };
    let (out_ptr, out_len) = if output.is_empty() {
        (ptr::null_mut(), 0)
    } else {
        (output.as_mut_ptr() as *mut c_void, output.len() as u32)
    };
    // SAFETY: the handle is valid for the lifetime of `file`; buffers are valid
    // for the stated lengths; no OVERLAPPED is used (handles are synchronous).
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            code,
            in_ptr,
            in_len,
            out_ptr,
            out_len,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(returned)
    }
}

/// Open a device/volume with zero access (query-only; no admin needed for disks).
fn open_query(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode(SHARE_RW)
        .open(path)
}

fn physical_drive_path(n: u32) -> String {
    format!(r"\\.\PhysicalDrive{n}")
}

// ---------------------------------------------------------------- elevation

pub fn is_elevated() -> Result<bool> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle; token is a valid out-pointer.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(io::Error::last_os_error()).context("OpenProcessToken failed");
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned = 0u32;
    // SAFETY: token is valid; the output buffer is a TOKEN_ELEVATION of the stated size.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
            mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    let err = io::Error::last_os_error();
    // SAFETY: token was opened above and is closed exactly once.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err(err).context("GetTokenInformation(TokenElevation) failed");
    }
    Ok(elevation.TokenIsElevated != 0)
}

// ---------------------------------------------------------------- IOCTL wrappers

/// Returns (disk size in bytes, bytes per sector).
pub fn disk_geometry(file: &File) -> Result<(u64, u32)> {
    let mut out = [0u8; 256];
    ioctl(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut out)
        .context("IOCTL_DISK_GET_DRIVE_GEOMETRY_EX failed")?;
    // DISK_GEOMETRY: Cylinders i64 @0, MediaType @8, Tracks @12, Sectors @16,
    // BytesPerSector @20; DiskSize i64 @24.
    let sector = u32_at(&out, 20);
    let size = u64_at(&out, 24);
    Ok((size, sector))
}

/// Returns (vendor + product, bus type, removable).
pub fn describe(file: &File) -> Result<(String, u32, bool)> {
    // STORAGE_PROPERTY_QUERY { PropertyId = StorageDeviceProperty (0),
    // QueryType = PropertyStandardQuery (0), AdditionalParameters[1] } -> all zero.
    let query = [0u8; 12];
    let mut out = vec![0u8; 2048];
    let n = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut out)
        .context("IOCTL_STORAGE_QUERY_PROPERTY failed")? as usize;
    out.truncate(n.min(2048));
    // STORAGE_DEVICE_DESCRIPTOR: RemovableMedia @10, VendorIdOffset @12,
    // ProductIdOffset @16, BusType @28.
    let removable = out.get(10).copied().unwrap_or(0) != 0;
    let vendor = cstr_at(&out, u32_at(&out, 12) as usize);
    let product = cstr_at(&out, u32_at(&out, 16) as usize);
    let bus = u32_at(&out, 28);
    let model = format!("{vendor} {product}").trim().to_string();
    Ok((if model.is_empty() { "(unknown)".into() } else { model }, bus, removable))
}

/// Disk numbers holding extents of an open volume.
fn disk_extents(file: &File) -> Result<Vec<u32>> {
    let mut out = vec![0u8; 4096];
    let n = ioctl(file, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut out)
        .context("IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS failed")? as usize;
    let count = u32_at(&out, 0) as usize;
    let mut disks = Vec::new();
    for i in 0..count {
        // Extents start at offset 8; each DISK_EXTENT is 24 bytes (DiskNumber u32 first).
        let off = 8 + i * 24;
        if off + 4 > n.min(out.len()) {
            break;
        }
        let d = u32_at(&out, off);
        if !disks.contains(&d) {
            disks.push(d);
        }
    }
    Ok(disks)
}

/// Remove the partition table from the disk (like Rufus / Raspberry Pi Imager do before writing).
pub fn delete_drive_layout(disk: &File) -> Result<()> {
    ioctl(disk, IOCTL_DISK_DELETE_DRIVE_LAYOUT, &[], &mut [])
        .context("IOCTL_DISK_DELETE_DRIVE_LAYOUT failed")?;
    Ok(())
}

pub fn update_disk_properties(disk: &File) -> Result<()> {
    ioctl(disk, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut [])
        .context("IOCTL_DISK_UPDATE_PROPERTIES failed")?;
    Ok(())
}

// ---------------------------------------------------------------- volumes

pub fn enumerate_volumes() -> Result<Vec<Volume>> {
    let mut names = Vec::new();
    let mut buf = [0u16; 260];
    // SAFETY: buf is valid for buf.len() u16s.
    let h = unsafe { FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32) };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error()).context("FindFirstVolumeW failed");
    }
    loop {
        names.push(from_wide(&buf));
        // SAFETY: h is a valid find handle; buf is valid for buf.len() u16s.
        if unsafe { FindNextVolumeW(h, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
            break; // normally ERROR_NO_MORE_FILES
        }
    }
    // SAFETY: h is valid and closed once.
    unsafe { FindVolumeClose(h) };

    let mut vols = Vec::new();
    for guid_path in names {
        let letters = volume_letters(&guid_path);
        // Volumes we cannot open/query (e.g. optical drives) simply have no disks.
        let disks = open_query(guid_path.trim_end_matches('\\'))
            .map_err(anyhow::Error::from)
            .and_then(|f| disk_extents(&f))
            .unwrap_or_default();
        vols.push(Volume { guid_path, letters, disks });
    }
    Ok(vols)
}

fn volume_letters(guid_path: &str) -> Vec<String> {
    let wide = to_wide(OsStr::new(guid_path));
    let mut buf = vec![0u16; 1024];
    let mut ret = 0u32;
    // SAFETY: wide is NUL-terminated; buf is valid for buf.len() u16s.
    let ok = unsafe {
        GetVolumePathNamesForVolumeNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, &mut ret)
    };
    if ok == 0 {
        return Vec::new();
    }
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .filter(|s| s.len() == 3 && s.ends_with(":\\"))
        .map(|s| s[..2].to_string())
        .collect()
}

/// `\\?\Volume{GUID}\` for the volume holding `path`.
fn volume_guid_for_path(path: &Path) -> Result<String> {
    let abs = std::path::absolute(path)
        .with_context(|| format!("cannot resolve absolute path of {}", path.display()))?;
    let wide = to_wide(abs.as_os_str());
    let mut mount = vec![0u16; 1024];
    // SAFETY: wide is NUL-terminated; mount is valid for its length.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) };
    if ok == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("GetVolumePathNameW failed for {}", abs.display()));
    }
    let mut guid = vec![0u16; 260];
    // SAFETY: mount is NUL-terminated (filled by the call above); guid valid for its length.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error()).with_context(|| {
            format!(
                "GetVolumeNameForVolumeMountPointW failed for {} (network or non-local volume?)",
                from_wide(&mount)
            )
        });
    }
    Ok(from_wide(&guid))
}

/// Physical disk numbers backing the volume that holds `path`.
pub fn disks_for_path(path: &Path) -> Result<Vec<u32>> {
    let guid = volume_guid_for_path(path)?;
    let f = open_query(guid.trim_end_matches('\\'))
        .with_context(|| format!("cannot open volume {guid}"))?;
    disk_extents(&f).with_context(|| format!("cannot get disk extents of {guid}"))
}

/// Disk number(s) hosting %SystemRoot%.
pub fn system_disk_numbers() -> Result<Vec<u32>> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    disks_for_path(Path::new(&root)).context("cannot determine the system disk")
}

/// Lock + dismount every volume that has an extent on `disk`. Keep the returned
/// handles alive until the write is finished; dropping them unlocks the volumes.
pub fn lock_and_dismount(disk: u32, volumes: &[Volume]) -> Result<Vec<File>> {
    let mut handles = Vec::new();
    for v in volumes.iter().filter(|v| v.disks.contains(&disk)) {
        let path = v.guid_path.trim_end_matches('\\');
        let label = if v.letters.is_empty() { path.to_string() } else { v.letters.join(",") };
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(SHARE_RW)
            .open(path)
            .with_context(|| format!("cannot open volume {label} for locking"))?;
        let mut last = None;
        let mut locked = false;
        for attempt in 0..5 {
            match ioctl(&f, FSCTL_LOCK_VOLUME, &[], &mut []) {
                Ok(_) => {
                    locked = true;
                    break;
                }
                Err(e) => {
                    last = Some(e);
                    if attempt < 4 {
                        thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        }
        if !locked {
            // Fall back to a forced dismount (invalidates other open handles),
            // then try to lock once more.
            eprintln!("note: could not lock {label}; forcing dismount (other programs' handles are invalidated)");
            ioctl(&f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
                .with_context(|| format!("forced FSCTL_DISMOUNT_VOLUME failed for {label}"))?;
            if let Err(e) = ioctl(&f, FSCTL_LOCK_VOLUME, &[], &mut []) {
                return Err(e).with_context(|| {
                    format!(
                        "FSCTL_LOCK_VOLUME failed for {label} even after dismount (is it in use? earlier error: {})",
                        last.map(|l| l.to_string()).unwrap_or_default()
                    )
                });
            }
        }
        ioctl(&f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
            .with_context(|| format!("FSCTL_DISMOUNT_VOLUME failed for {label}"))?;
        handles.push(f);
    }
    Ok(handles)
}

// ---------------------------------------------------------------- disks

/// Open `\\.\PhysicalDriveN` for writing (unbuffered, write-through).
pub fn open_disk_rw(n: u32) -> Result<File> {
    let path = physical_drive_path(n);
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(SHARE_RW)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)
        .open(&path)
        .with_context(|| format!("cannot open {path} for read/write (administrator needed)"))
}

/// Probe physical disks 0..64. Works without administrator rights.
pub fn list_disks() -> Result<Vec<DiskInfo>> {
    let volumes = enumerate_volumes().unwrap_or_else(|e| {
        eprintln!("warning: volume enumeration failed: {e:#}");
        Vec::new()
    });
    let system = system_disk_numbers().unwrap_or_else(|e| {
        eprintln!("warning: {e:#}");
        Vec::new()
    });

    let mut disks = Vec::new();
    for n in 0..MAX_DISKS {
        let path = physical_drive_path(n);
        let f = match open_query(&path) {
            Ok(f) => f,
            Err(_) => continue, // gaps are possible
        };
        let info = (|| -> Result<DiskInfo> {
            let (model, bus, removable) = describe(&f)?;
            let (size, _) = disk_geometry(&f).unwrap_or((0, 512));
            let mut letters: Vec<String> = volumes
                .iter()
                .filter(|v| v.disks.contains(&n))
                .flat_map(|v| v.letters.iter().cloned())
                .collect();
            letters.sort();
            letters.dedup();
            Ok(DiskInfo {
                number: n,
                model,
                bus,
                size,
                removable,
                letters,
                is_system: system.contains(&n),
            })
        })();
        match info {
            Ok(i) => disks.push(i),
            Err(e) => eprintln!("warning: could not query {path}: {e:#}"),
        }
    }
    Ok(disks)
}


// ---------------------------------------------------------------- registry (HKCU) / shell

fn win32_err(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

/// Create (if needed) `HKCU\<key>` and set a REG_SZ value (`None` = the default value).
pub fn reg_set_string(key: &str, value_name: Option<&str>, data: &str) -> Result<()> {
    let wkey = to_wide(OsStr::new(key));
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: wkey is NUL-terminated; hkey is a valid out-pointer.
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wkey.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(win32_err(rc)).with_context(|| format!("RegCreateKeyExW failed for HKCU: {key}"));
    }
    let wname = value_name.map(|n| to_wide(OsStr::new(n)));
    let wdata = to_wide(OsStr::new(data));
    // SAFETY: hkey is open; the name (if any) and data are NUL-terminated UTF-16;
    // the byte count covers the whole data buffer including the terminator.
    let rc = unsafe {
        RegSetValueExW(
            hkey,
            wname.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
            0,
            REG_SZ,
            wdata.as_ptr() as *const u8,
            (wdata.len() * 2) as u32,
        )
    };
    // SAFETY: hkey was opened above and is closed once.
    unsafe { RegCloseKey(hkey) };
    if rc != 0 {
        return Err(win32_err(rc)).with_context(|| format!("RegSetValueExW failed for HKCU: {key}"));
    }
    Ok(())
}

/// Read a REG_SZ value from `HKCU\<key>`; `None` if it does not exist.
pub fn reg_get_string(key: &str, value_name: Option<&str>) -> Option<String> {
    let wkey = to_wide(OsStr::new(key));
    let wname = value_name.map(|n| to_wide(OsStr::new(n)));
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: all pointers are valid for the sizes given.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wkey.as_ptr(),
            wname.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if rc != 0 {
        return None;
    }
    Some(from_wide(&buf))
}

/// Delete `HKCU\<key>` and everything below it. Returns false if it did not exist.
pub fn reg_delete_tree(key: &str) -> Result<bool> {
    let wkey = to_wide(OsStr::new(key));
    // SAFETY: wkey is NUL-terminated.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wkey.as_ptr()) };
    match rc {
        0 => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        _ => Err(win32_err(rc)).with_context(|| format!("RegDeleteTreeW failed for HKCU: {key}")),
    }
}

/// Tell Explorer that file associations / shell verbs changed.
pub fn notify_assoc_changed() {
    // SAFETY: null item pointers are valid for SHCNE_ASSOCCHANGED with SHCNF_IDLIST.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, ptr::null(), ptr::null()) };
}

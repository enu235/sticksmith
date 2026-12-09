//! All Win32 / IOCTL wrappers. `unsafe` is contained in this module.

use anyhow::{Context, Result};
use std::ffi::{c_void, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{io, mem, ptr, thread};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    DeleteVolumeMountPointW, GetLogicalDrives, GetVolumeInformationW, QueryDosDeviceW, SetVolumeMountPointW,
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, GetVolumePathNamesForVolumeNameW, FILE_FLAG_NO_BUFFERING,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::Storage::Vhd::{
    AttachVirtualDisk, DetachVirtualDisk, GetVirtualDiskPhysicalPath, OpenVirtualDisk,
    ATTACH_VIRTUAL_DISK_FLAG_NO_DRIVE_LETTER, ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY,
    DETACH_VIRTUAL_DISK_FLAG_NONE, OPEN_VIRTUAL_DISK_FLAG_NONE, VIRTUAL_DISK_ACCESS_READ,
    VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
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

/// GUID paths (`\?\Volume{...}\`) of all volumes, including ones without a drive letter.
pub fn volume_names() -> Result<Vec<String>> {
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
    Ok(names)
}

pub fn enumerate_volumes() -> Result<Vec<Volume>> {
    let names = volume_names()?;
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

pub fn volume_letters(guid_path: &str) -> Vec<String> {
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

/// FSCTL_LOCK_VOLUME (5 tries) then FSCTL_DISMOUNT_VOLUME; falls back to a forced dismount.
fn lock_then_dismount(f: &File, label: &str) -> Result<()> {
    let mut last = None;
    let mut locked = false;
    for attempt in 0..5 {
        match ioctl(f, FSCTL_LOCK_VOLUME, &[], &mut []) {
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
        // Forced dismount (invalidates other open handles), then try to lock once more.
        eprintln!("note: could not lock {label}; forcing dismount (other programs' handles are invalidated)");
        ioctl(f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
            .with_context(|| format!("forced FSCTL_DISMOUNT_VOLUME failed for {label}"))?;
        if let Err(e) = ioctl(f, FSCTL_LOCK_VOLUME, &[], &mut []) {
            return Err(e).with_context(|| {
                format!(
                    "FSCTL_LOCK_VOLUME failed for {label} even after dismount (is it in use? earlier error: {})",
                    last.map(|l| l.to_string()).unwrap_or_default()
                )
            });
        }
    }
    ioctl(f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
        .with_context(|| format!("FSCTL_DISMOUNT_VOLUME failed for {label}"))?;
    Ok(())
}

/// Lock + dismount a single volume (GUID path), then release it; Windows remounts it on next access.
pub fn dismount_volume(guid_path: &str) -> Result<()> {
    let path = guid_path.trim_end_matches('\\');
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(SHARE_RW)
        .open(path)
        .with_context(|| format!("cannot open volume {path}"))?;
    lock_then_dismount(&f, path)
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
        lock_then_dismount(&f, &label)?;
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

// ---------------------------------------------------------------- ISO mount, folder mounts, formatting

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// {EC984AEC-A0F9-47e9-901F-71415A66345B}
const VENDOR_MICROSOFT: GUID = GUID {
    data1: 0xEC98_4AEC,
    data2: 0xA0F9,
    data3: 0x47E9,
    data4: [0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B],
};
const ERROR_SHARING_VIOLATION_CODE: u32 = 32;

/// A unique, empty folder under %TEMP% for mounting a volume.
pub fn temp_mount_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("sticksmith-{}-{tag}", std::process::id()))
}

fn with_trailing_backslash(p: &Path) -> Vec<u16> {
    let mut s = p.as_os_str().to_os_string();
    if !s.to_string_lossy().ends_with('\\') {
        s.push("\\");
    }
    to_wide(&s)
}

/// A volume mounted at an (empty) NTFS folder; unmounted and removed on drop.
pub struct FolderMount {
    dir: PathBuf,
}

impl FolderMount {
    /// `volume_guid_path` is `\\?\Volume{GUID}\`.
    pub fn new(dir: PathBuf, volume_guid_path: &str) -> Result<FolderMount> {
        // Clean up a leftover from a crashed run.
        if dir.exists() {
            let w = with_trailing_backslash(&dir);
            // SAFETY: w is NUL-terminated.
            unsafe { DeleteVolumeMountPointW(w.as_ptr()) };
            let _ = std::fs::remove_dir(&dir);
        }
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create mount folder {}", dir.display()))?;
        let mp = with_trailing_backslash(&dir);
        let vol = to_wide(OsStr::new(volume_guid_path));
        // SAFETY: both strings are NUL-terminated.
        let ok = unsafe { SetVolumeMountPointW(mp.as_ptr(), vol.as_ptr()) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_dir(&dir);
            return Err(err).with_context(|| {
                format!("SetVolumeMountPointW failed mounting {volume_guid_path} at {}", dir.display())
            });
        }
        Ok(FolderMount { dir })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Confirm the folder really hosts `expected` (`\\?\Volume{GUID}\`), so two mounts can
    /// never silently end up on the same volume.
    pub fn check_volume(&self, expected: &str) -> Result<()> {
        let mp = with_trailing_backslash(&self.dir);
        let mut guid = vec![0u16; 260];
        // SAFETY: mp is NUL-terminated; guid is valid for its length.
        let ok = unsafe { GetVolumeNameForVolumeMountPointW(mp.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) };
        if ok == 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("cannot query the volume mounted at {}", self.dir.display()));
        }
        let got = from_wide(&guid);
        if !got.trim_end_matches('\\').eq_ignore_ascii_case(expected.trim_end_matches('\\')) {
            anyhow::bail!(
                "internal error: mount folder {} shows volume {got}, expected {expected}",
                self.dir.display()
            );
        }
        Ok(())
    }
}

impl Drop for FolderMount {
    fn drop(&mut self) {
        let mp = with_trailing_backslash(&self.dir);
        // SAFETY: mp is NUL-terminated.
        unsafe { DeleteVolumeMountPointW(mp.as_ptr()) };
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn dos_device_target(guid_path: &str) -> String {
    let name = guid_path.trim_start_matches(r"\\?\").trim_end_matches('\\');
    let wname = to_wide(OsStr::new(name));
    let mut buf = vec![0u16; 1024];
    // SAFETY: wname is NUL-terminated; buf is valid for its length.
    let n = unsafe { QueryDosDeviceW(wname.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 {
        return String::new();
    }
    from_wide(&buf)
}

/// Volume label of the volume mounted at `root`.
pub fn volume_label(root: &Path) -> Option<String> {
    let w = with_trailing_backslash(root);
    let mut name = vec![0u16; 261];
    // SAFETY: w is NUL-terminated; name is valid for its length; the other out-pointers are null.
    let ok = unsafe {
        GetVolumeInformationW(
            w.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(from_wide(&name))
}

/// An ISO attached read-only (without a drive letter) and mounted at a temp folder.
/// Dropping unmounts the folder and detaches the image (the attach is not permanent).
pub struct IsoMount {
    handle: HANDLE,
    folder: Option<FolderMount>,
    /// Volume GUID root path, used when no folder mount was made.
    root: PathBuf,
}

impl IsoMount {
    /// Full mount at a temp folder (needs administrator rights).
    pub fn mount(image: &Path) -> Result<IsoMount> {
        Self::mount_impl(image, true)
    }

    /// Attach read-only and expose the volume by its GUID path only; works without admin rights.
    pub fn mount_for_scan(image: &Path) -> Result<IsoMount> {
        Self::mount_impl(image, false)
    }

    fn mount_impl(image: &Path, folder: bool) -> Result<IsoMount> {
        let abs = std::path::absolute(image)
            .with_context(|| format!("cannot resolve {}", image.display()))?;
        let wpath = to_wide(abs.as_os_str());
        let vst = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO, VendorId: VENDOR_MICROSOFT };
        let mut handle: HANDLE = ptr::null_mut();
        // SAFETY: vst and wpath outlive the call; handle is a valid out-pointer.
        let rc = unsafe {
            OpenVirtualDisk(&vst, wpath.as_ptr(), VIRTUAL_DISK_ACCESS_READ, OPEN_VIRTUAL_DISK_FLAG_NONE, ptr::null(), &mut handle)
        };
        if rc != 0 {
            return Err(win32_err(rc)).context("OpenVirtualDisk failed (cannot open the image)");
        }
        // SAFETY: handle is a valid virtual disk handle; null parameters/overlapped are allowed.
        let rc = unsafe {
            AttachVirtualDisk(
                handle,
                ptr::null_mut(),
                ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_NO_DRIVE_LETTER,
                0,
                ptr::null(),
                ptr::null(),
            )
        };
        if rc != 0 {
            // SAFETY: handle was opened above.
            unsafe { CloseHandle(handle) };
            if rc == ERROR_SHARING_VIOLATION_CODE {
                anyhow::bail!("The image is mounted in Explorer. Eject it and try again.");
            }
            return Err(win32_err(rc)).context("AttachVirtualDisk failed (cannot mount the image)");
        }
        let mut mount = IsoMount { handle, folder: None, root: PathBuf::new() };

        let mut size = 520u32;
        let mut pbuf = vec![0u16; 260];
        // SAFETY: pbuf is valid for `size` bytes.
        let rc = unsafe { GetVirtualDiskPhysicalPath(handle, &mut size, pbuf.as_mut_ptr()) };
        if rc != 0 {
            return Err(win32_err(rc)).context("GetVirtualDiskPhysicalPath failed");
        }
        let phys = from_wide(&pbuf);
        let digits: String = phys
            .to_ascii_lowercase()
            .rsplit("cdrom")
            .next()
            .unwrap_or("")
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            anyhow::bail!("unexpected device path for the mounted image: {phys}");
        }
        let target = format!(r"\Device\CdRom{digits}");

        let mut volume = None;
        for _ in 0..20 {
            for v in volume_names().unwrap_or_default() {
                if dos_device_target(&v).eq_ignore_ascii_case(&target) {
                    volume = Some(v);
                    break;
                }
            }
            if volume.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
        let volume = volume.with_context(|| format!("the mounted image ({target}) did not show up as a volume"))?;
        if folder {
            mount.folder = Some(FolderMount::new(temp_mount_dir("iso"), &volume)?);
        } else {
            mount.root = PathBuf::from(&volume);
        }
        Ok(mount)
    }

    pub fn path(&self) -> &Path {
        self.folder.as_ref().map(|f| f.path()).unwrap_or(self.root.as_path())
    }
}

impl Drop for IsoMount {
    fn drop(&mut self) {
        self.folder.take();
        // SAFETY: handle is valid and closed once; detaching a non-permanent attach.
        unsafe {
            DetachVirtualDisk(self.handle, DETACH_VIRTUAL_DISK_FLAG_NONE, 0);
            CloseHandle(self.handle);
        }
    }
}

/// Give a volume the first free drive letter (D: onwards) unless it already has one.
/// Returns the letter, e.g. "E:".
pub fn ensure_drive_letter(volume_guid_path: &str) -> Result<String> {
    if let Some(l) = volume_letters(volume_guid_path).first() {
        return Ok(l.clone());
    }
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    for (i, c) in (b'D'..=b'Z').enumerate() {
        let bit = 3 + i as u32;
        if mask & (1 << bit) == 0 {
            let letter = format!("{}:", c as char);
            let mp = to_wide(OsStr::new(&format!("{letter}\\")));
            let vol = to_wide(OsStr::new(volume_guid_path));
            // SAFETY: both strings are NUL-terminated.
            if unsafe { SetVolumeMountPointW(mp.as_ptr(), vol.as_ptr()) } != 0 {
                return Ok(letter);
            }
        }
    }
    anyhow::bail!("no free drive letter available")
}

pub use crate::plan::FileSystem;

// ---------------------------------------------------------------- MBR layout

/// One MBR partition entry for `write_mbr_layout`.
#[derive(Clone, Copy, Debug)]
pub struct MbrPart {
    pub offset: u64,
    pub length: u64,
    pub part_type: u8,
    pub active: bool,
}

// DRIVE_LAYOUT_INFORMATION_EX: style u32, count u32, 40-byte union (GPT variant), then entries.
const DLI_HEADER: usize = 48;
// PARTITION_INFORMATION_EX: 32 bytes of fields, then a 112-byte union (GPT variant).
const PI_SIZE: usize = 144;

/// Build the DRIVE_LAYOUT_INFORMATION_EX buffer (MBR, always 4 entries).
fn build_layout(parts: &[MbrPart], signature: u32, sector: u32) -> Vec<u64> {
    let mut buf = vec![0u64; (DLI_HEADER + 4 * PI_SIZE) / 8];
    // SAFETY: the Vec<u64> is viewed as bytes of the same length; u8 has no alignment needs.
    let b: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
    b[0..4].copy_from_slice(&0u32.to_le_bytes()); // PARTITION_STYLE_MBR
    b[4..8].copy_from_slice(&4u32.to_le_bytes());
    b[8..12].copy_from_slice(&signature.to_le_bytes());
    for i in 0..4 {
        let e = &mut b[DLI_HEADER + i * PI_SIZE..DLI_HEADER + (i + 1) * PI_SIZE];
        e[0..4].copy_from_slice(&0u32.to_le_bytes()); // style MBR
        e[24..28].copy_from_slice(&((i as u32) + 1).to_le_bytes());
        e[28] = 1; // RewritePartition
        if let Some(p) = parts.get(i) {
            e[8..16].copy_from_slice(&(p.offset as i64).to_le_bytes());
            e[16..24].copy_from_slice(&(p.length as i64).to_le_bytes());
            e[32] = p.part_type;
            e[33] = p.active as u8;
            e[34] = 1; // RecognizedPartition
            e[36..40].copy_from_slice(&((p.offset / sector as u64) as u32).to_le_bytes());
        }
    }
    buf
}

/// Write a fresh MBR partition table (up to 4 partitions) straight to the disk, so Windows
/// never has to synthesize one. A removable stick without a valid MBR is shown as a
/// "superfloppy": one synthetic partition at offset 0 spanning the disk, which
/// Clear-Disk / Initialize-Disk / New-Partition cannot remove. The caller holds the disk
/// handle and the volume locks.
pub fn write_mbr_layout(disk: &File, parts: &[MbrPart]) -> Result<()> {
    use windows_sys::Win32::System::Ioctl::{IOCTL_DISK_CREATE_DISK, IOCTL_DISK_SET_DRIVE_LAYOUT_EX};
    if parts.is_empty() || parts.len() > 4 {
        anyhow::bail!("an MBR holds 1 to 4 partitions");
    }
    let (_, sector) = disk_geometry(disk)?;
    if sector == 0 {
        anyhow::bail!("unknown sector size");
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let mut signature = (nanos ^ (nanos >> 32) ^ ((std::process::id() as u64) << 16)) as u32;
    if signature == 0 {
        signature = 0x5354_4B53;
    }

    // CREATE_DISK: style MBR, Mbr.Signature.
    let mut cd = [0u8; 24];
    cd[0..4].copy_from_slice(&0u32.to_le_bytes());
    cd[4..8].copy_from_slice(&signature.to_le_bytes());
    ioctl(disk, IOCTL_DISK_CREATE_DISK, &cd, &mut []).context("IOCTL_DISK_CREATE_DISK failed")?;

    let layout = build_layout(parts, signature, sector);
    // SAFETY: byte view of the u64 buffer.
    let bytes = unsafe { std::slice::from_raw_parts(layout.as_ptr() as *const u8, layout.len() * 8) };
    ioctl(disk, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])
        .context("IOCTL_DISK_SET_DRIVE_LAYOUT_EX failed")?;
    update_disk_properties(disk)
}

/// PowerShell script that waits for the partition at `offset`/`length` (written by
/// `write_mbr_layout`) and formats it. Never partitions or clears the disk.
pub fn build_format_script(
    number: u32,
    expect_size: u64,
    allow_non_usb: bool,
    fs: FileSystem,
    label: &str,
    offset: u64,
    length: u64,
) -> String {
    let label = crate::plan::sanitize_label(label);
    format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'\n\
try {{\n\
  Update-Disk -Number {number}\n\
  $d = Get-Disk -Number {number}\n\
  if ($d.Size -ne {expect_size}) {{ throw 'The disk size changed.' }}\n\
  if ($d.IsSystem -or $d.IsBoot) {{ throw 'Refusing to format a system or boot disk.' }}\n\
  if ($d.BusType -ne 'USB' -and -not ${allow}) {{ throw 'The disk is not a USB disk.' }}\n\
  Write-Output 'STEP=wait-partition'\n\
  $p = $null\n\
  for ($i = 0; $i -lt 40 -and -not $p; $i++) {{\n\
    Update-Disk -Number {number}\n\
    $p = Get-Partition -DiskNumber {number} -ErrorAction SilentlyContinue | Where-Object {{ $_.Offset -eq {offset} -and $_.Size -eq {length} }} | Select-Object -First 1\n\
    if (-not $p) {{ Start-Sleep -Milliseconds 500 }}\n\
  }}\n\
  if (-not $p) {{ throw 'Windows did not show the new partition (offset {offset}, size {length}) within 20 seconds.' }}\n\
  Write-Output 'STEP=format'\n\
  $null = Format-Volume -Partition $p -FileSystem {fsname} -NewFileSystemLabel '{label}' -Force -Confirm:$false\n\
  $v = Get-Partition -DiskNumber {number} -PartitionNumber $p.PartitionNumber | Get-Volume\n\
  Write-Output ('VOLUME=' + $v.Path)\n\
}} catch {{\n\
  [Console]::Error.WriteLine($_.Exception.Message)\n\
  exit 1\n\
}}\n",
        allow = if allow_non_usb { "true" } else { "false" },
        fsname = fs.ps_name(),
    )
}

/// Local time as HH:MM:SS (for progress lines in logs).
pub fn local_time_hms() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: SYSTEMTIME is plain data and GetLocalTime fills it.
    let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}

fn encode_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64(&bytes)
}

/// Run a script in Windows PowerShell (not PowerShell 7), hidden, via `-EncodedCommand`.
fn run_powershell(script: &str) -> Result<std::process::Output> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let ps = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    std::process::Command::new(&ps)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"])
        .arg(encode_command(script))
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("cannot run {}", ps.display()))
}

/// Exactly one ASCII letter A-Z plus a colon, e.g. "E:".
pub fn is_drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_uppercase() && b[1] == b':'
}

/// PowerShell script that checks the Authenticode signature of the private copy of the
/// image's `bootsect.exe` and only then runs it against `letter` (e.g. "E:"). The letter is
/// validated here because it ends up on a command line.
pub fn build_bootsect_script(copy_path: &str, letter: &str) -> Result<String> {
    if !is_drive_letter(letter) {
        anyhow::bail!("'{letter}' is not a drive letter");
    }
    let path = copy_path.replace('\'', "''");
    Ok(format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'\n\
try {{\n\
  $copy = '{path}'\n\
  $sig = Get-AuthenticodeSignature -LiteralPath $copy\n\
  $org = '(^|,\\s*)O=Microsoft Corporation(,|$)'\n\
  if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate -or $sig.SignerCertificate.Subject -notmatch $org -or $sig.SignerCertificate.Issuer -notmatch $org) {{ throw 'bootsect.exe in the image is not signed by Microsoft' }}\n\
  Write-Output 'STEP=bootsect'\n\
  $ErrorActionPreference='Continue'\n\
  $out = (& $copy /nt60 {letter} /mbr /force 2>&1 | Out-String).Trim()\n\
  $code = $LASTEXITCODE\n\
  $ErrorActionPreference='Stop'\n\
  Write-Output ('BOOTSECT=' + $code + ' ' + $out)\n\
  if ($code -ne 0) {{ throw ('bootsect.exe failed with exit code ' + $code + ': ' + $out) }}\n\
}} catch {{\n\
  [Console]::Error.WriteLine($_.Exception.Message)\n\
  exit 1\n\
}}\n"
    ))
}

/// Run the (already copied) `bootsect.exe` against `letter` after the signature check in
/// `build_bootsect_script`. Runs Windows PowerShell hidden.
pub fn run_bootsect(copy: &Path, letter: &str) -> Result<()> {
    let script = build_bootsect_script(&copy.to_string_lossy(), letter)?;
    let out = run_powershell(&script)?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let msg = stderr.trim();
    anyhow::bail!("{}", if msg.is_empty() { "bootsect.exe failed (no error text)" } else { msg })
}

/// Read the first 4096 bytes of `\\.\PhysicalDrive<n>` through a fresh read-only handle
/// (4096 is a whole number of sectors for 512 and 4K disks). Returns (bytes, sector size).
pub fn read_disk_head(number: u32) -> Result<(Vec<u8>, u32)> {
    use crate::copy::{read_full, AlignedBuf};
    let path = physical_drive_path(number);
    let mut f = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_RW)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(&path)
        .with_context(|| format!("cannot open {path} for reading"))?;
    let (_, sector) = disk_geometry(&f)?;
    let mut buf = AlignedBuf::new(4096, 4096);
    let n = read_full(&mut f, buf.as_mut_slice()).with_context(|| format!("cannot read the start of {path}"))?;
    if n < 4096 {
        anyhow::bail!("read only {n} bytes from the start of {path}");
    }
    Ok((buf.as_mut_slice().to_vec(), sector))
}

/// Format the partition at `offset`/`length` (created by `write_mbr_layout`). Returns the
/// new volume's GUID path (`\?\Volume{...}\`). Runs Windows PowerShell hidden.
pub fn format_partition(
    number: u32,
    expect: &DiskInfo,
    allow_non_usb: bool,
    fs: FileSystem,
    label: &str,
    offset: u64,
    length: u64,
) -> Result<String> {
    let script = build_format_script(number, expect.size, allow_non_usb, fs, label, offset, length);
    let out = run_powershell(&script)?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let msg = stderr.trim();
        let steps: Vec<&str> = stdout.lines().map(str::trim).filter(|l| l.starts_with("STEP=")).collect();
        let last = steps.last().map(|s| format!(" (last step started: {})", &s[5..])).unwrap_or_default();
        anyhow::bail!(
            "partitioning/formatting disk {number} failed{last}: {}\nPowerShell output: {}",
            if msg.is_empty() { "(no error text)" } else { msg },
            stdout.trim()
        );
    }
    stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("VOLUME="))
        .map(|v| v.trim().to_string())
        .filter(|v| v.starts_with(r"\\?\Volume"))
        .with_context(|| format!("could not find the new volume in the PowerShell output: {}", stdout.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn format_script_contains_guards() {
        let s = build_format_script(3, 16_000_000_000, false, FileSystem::Fat32, "win x64!", 1_048_576, 15_000_000_000);
        assert!(s.contains("Get-Disk -Number 3"));
        assert!(s.contains("$d.Size -ne 16000000000"));
        assert!(s.contains("-not $false"));
        assert!(s.contains("$_.Offset -eq 1048576 -and $_.Size -eq 15000000000"));
        assert!(s.contains("-NewFileSystemLabel 'WIN_X64'"));
        assert!(s.contains("STEP=format") && s.find("IsSystem").unwrap() < s.find("Format-Volume").unwrap());
        for bad in ["Clear-Disk", "Initialize-Disk", "New-Partition"] {
            assert!(!s.contains(bad));
        }
        let s = build_format_script(1, 1, true, FileSystem::ExFat, "X", 1, 1);
        assert!(s.contains("-not $true") && s.contains("-FileSystem exFAT"));
    }

    #[test]
    fn bootsect_script_checks_signature_before_running() {
        let s = build_bootsect_script(r"C:\Temp\it's\bootsect.exe", "E:").unwrap();
        assert!(s.contains(r"$copy = 'C:\Temp\it''s\bootsect.exe'"), "{s}");
        assert!(s.contains("Get-AuthenticodeSignature -LiteralPath $copy"));
        assert!(s.contains("$sig.Status -ne 'Valid'"));
        assert!(s.contains("SignerCertificate.Subject -notmatch $org") && s.contains("SignerCertificate.Issuer -notmatch $org"));
        assert!(s.contains("O=Microsoft Corporation"));
        assert!(s.contains("bootsect.exe in the image is not signed by Microsoft"));
        assert!(s.contains("& $copy /nt60 E: /mbr /force"));
        assert!(s.find("Get-AuthenticodeSignature").unwrap() < s.find("throw 'bootsect.exe in the image").unwrap());
        assert!(s.find("throw 'bootsect.exe in the image").unwrap() < s.find("& $copy").unwrap());
        assert!(s.contains("$LASTEXITCODE") && s.contains("$code -ne 0"));
        for bad in ["Clear-Disk", "Format-Volume", "Get-Disk"] {
            assert!(!s.contains(bad));
        }
    }

    #[test]
    fn bootsect_rejects_bad_drive_letters() {
        for ok in ["A:", "E:", "Z:"] {
            assert!(is_drive_letter(ok) && build_bootsect_script("x", ok).is_ok());
        }
        for bad in ["", "E", ":", "e:", "EE:", "E:\\", "1:", "E: & calc", "\u{c9}:", "E;"] {
            assert!(!is_drive_letter(bad), "{bad}");
            assert!(build_bootsect_script("x", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn layout_struct_sizes_and_bytes() {
        use windows_sys::Win32::System::Ioctl::{CREATE_DISK, DRIVE_LAYOUT_INFORMATION_EX, PARTITION_INFORMATION_EX};
        assert_eq!(std::mem::size_of::<CREATE_DISK>(), 24);
        assert_eq!(std::mem::size_of::<PARTITION_INFORMATION_EX>(), PI_SIZE);
        assert_eq!(std::mem::size_of::<DRIVE_LAYOUT_INFORMATION_EX>(), DLI_HEADER + PI_SIZE);
        let parts = [MbrPart { offset: 1 << 20, length: 8 << 20, part_type: 0x0C, active: true }];
        let buf = build_layout(&parts, 0xDEAD_BEEF, 512);
        let b: Vec<u8> = buf.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(b.len(), DLI_HEADER + 4 * PI_SIZE);
        assert_eq!(&b[4..8], &4u32.to_le_bytes());
        assert_eq!(&b[8..12], &0xDEAD_BEEFu32.to_le_bytes());
        let e0 = &b[DLI_HEADER..DLI_HEADER + PI_SIZE];
        assert_eq!(&e0[8..16], &(1i64 << 20).to_le_bytes());
        assert_eq!(&e0[16..24], &(8i64 << 20).to_le_bytes());
        assert_eq!(&e0[24..28], &1u32.to_le_bytes());
        assert_eq!((e0[28], e0[32], e0[33], e0[34]), (1, 0x0C, 1, 1));
        assert_eq!(&e0[36..40], &2048u32.to_le_bytes());
        let e1 = &b[DLI_HEADER + PI_SIZE..DLI_HEADER + 2 * PI_SIZE];
        assert_eq!((e1[28], e1[32], e1[33]), (1, 0, 0));
        assert_eq!(&e1[16..24], &[0u8; 8]);
    }

    #[test]
    fn two_partition_layout_and_format_scripts() {
        let parts = [
            MbrPart { offset: 1 << 20, length: 2 << 30, part_type: 0x0C, active: true },
            MbrPart { offset: (1 << 20) + (2 << 30), length: 8 << 30, part_type: 0x07, active: false },
        ];
        let b: Vec<u8> = build_layout(&parts, 1, 512).iter().flat_map(|w| w.to_le_bytes()).collect();
        let e1 = &b[DLI_HEADER + PI_SIZE..DLI_HEADER + 2 * PI_SIZE];
        assert_eq!(&e1[8..16], &((1i64 << 20) + (2i64 << 30)).to_le_bytes());
        assert_eq!((e1[24], e1[32], e1[33], e1[34]), (2, 0x07, 0, 1));
        // Each format script matches only its own partition, by offset and size.
        let s1 = build_format_script(3, 1, false, FileSystem::Fat32, "BOOT", parts[0].offset, parts[0].length);
        let s2 = build_format_script(3, 1, false, FileSystem::ExFat, "WIN-X64", parts[1].offset, parts[1].length);
        assert!(s1.contains("$_.Offset -eq 1048576 -and $_.Size -eq 2147483648"));
        assert!(s2.contains("$_.Offset -eq 2148532224 -and $_.Size -eq 8589934592"));
        assert!(s2.contains("-FileSystem exFAT") && s2.contains("-NewFileSystemLabel 'WIN-X64'"));
    }
}

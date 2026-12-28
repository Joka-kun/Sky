// Sky by NEXCORE · Created by Teo
// SPDX-License-Identifier: MPL-2.0
// Native NT handle-relative filesystem. This module does not grant process
// execution authority. Every directory component is held without share-delete;
// every leaf is opened without share-write/delete, and all reparse points and
// multi-link files are rejected before bytes are read or written.
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};

type Handle = *mut c_void;
const READ: u32 = 0x0012_0089; // FILE_GENERIC_READ
const WRITE: u32 = 0x0012_0116; // FILE_GENERIC_WRITE
const SYNCHRONIZE: u32 = 0x0010_0000;
const DIRECTORY: u32 = 0x1;
const NON_DIRECTORY: u32 = 0x40;
const SYNC: u32 = 0x20;
const OPEN_REPARSE: u32 = 0x0020_0000;
const REPARSE_ATTRIBUTE: u32 = 0x400;
const DELETE: u32 = 0x0001_0000;
static CREATE_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_BYTES: usize = 4_194_304;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}
#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root: Handle,
    name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_qos: *mut c_void,
}
#[repr(C)]
struct IoStatus {
    status: usize,
    information: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct FileInfo {
    attributes: u32,
    created_low: u32,
    created_high: u32,
    access_low: u32,
    access_high: u32,
    write_low: u32,
    write_high: u32,
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut Handle,
        access: u32,
        attrs: *mut ObjectAttributes,
        status: *mut IoStatus,
        allocation: *mut i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *mut c_void,
        ea_len: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file: Handle,
        status: *mut IoStatus,
        information: *mut c_void,
        length: u32,
        class: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        attributes: u32,
        template: Handle,
    ) -> Handle;
    fn GetFileInformationByHandle(handle: Handle, info: *mut FileInfo) -> i32;
    fn GetFileType(handle: Handle) -> u32;
    fn GetCurrentProcess() -> Handle;
    fn LocalFree(memory: Handle) -> Handle;
    fn SetFileInformationByHandle(file: Handle, class: u32, info: *const c_void, size: u32) -> i32;
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        buffer: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: Handle, string: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string: *const u16,
        revision: u32,
        descriptor: *mut Handle,
        size: *mut u32,
    ) -> i32;
    fn GetSecurityInfo(
        file: Handle,
        kind: u32,
        requested: u32,
        owner: *mut Handle,
        group: *mut Handle,
        dacl: *mut Handle,
        sacl: *mut Handle,
        sd: *mut Handle,
    ) -> u32;
    fn GetSecurityDescriptorControl(sd: Handle, control: *mut u16, revision: *mut u32) -> i32;
    fn GetAce(acl: Handle, index: u32, ace: *mut Handle) -> i32;
    fn EqualSid(a: Handle, b: Handle) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn last_error() -> String {
    std::io::Error::last_os_error().to_string()
}
fn info(file: &File) -> Result<FileInfo, String> {
    let mut value: FileInfo = unsafe { std::mem::zeroed() };
    if unsafe { GetFileType(file.as_raw_handle()) } != 1 {
        return Err("non-disk object rejected".into());
    }
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut value) } == 0 {
        return Err(last_error());
    }
    if value.attributes & REPARSE_ATTRIBUTE != 0 {
        return Err("reparse point rejected".into());
    }
    Ok(value)
}
fn identity(i: &FileInfo) -> (u64, u64) {
    (
        i.volume as u64,
        ((i.index_high as u64) << 32) | i.index_low as u64,
    )
}
fn stable(a: &FileInfo, b: &FileInfo) -> bool {
    identity(a) == identity(b)
        && a.attributes == b.attributes
        && a.links == b.links
        && a.size_high == b.size_high
        && a.size_low == b.size_low
        && a.write_low == b.write_low
        && a.write_high == b.write_high
}
fn owner_only(file: &File) -> Result<bool, String> {
    let mut dacl = null_mut();
    let mut sd = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            1,
            4,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if code != 0 {
        return Err(format!("file ACL query failed: {code}"));
    }
    let checked = (|| {
        let mut ctrl = 0u16;
        let mut rev = 0;
        if unsafe { GetSecurityDescriptorControl(sd, &mut ctrl, &mut rev) } == 0 {
            return Err(last_error());
        }
        if ctrl & 0x1000 == 0 || dacl.is_null() {
            return Ok(false);
        }
        let count = unsafe { *dacl.cast::<u8>().add(4).cast::<u16>() };
        if count != 1 {
            return Ok(false);
        }
        let mut ace = null_mut();
        if unsafe { GetAce(dacl, 0, &mut ace) } == 0 {
            return Err(last_error());
        }
        if unsafe { *ace.cast::<u8>() } != 0 {
            return Ok(false);
        }
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut token) } == 0 {
            return Err(last_error());
        }
        let token = unsafe { File::from_raw_handle(token) };
        let mut len = 0;
        unsafe {
            GetTokenInformation(token.as_raw_handle(), 1, null_mut(), 0, &mut len);
        }
        if len == 0 || len > 16384 {
            return Err("invalid token size".into());
        }
        let mut buffer = vec![0usize; (len as usize).div_ceil(std::mem::size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                1,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        } == 0
        {
            return Err(last_error());
        }
        let sid = unsafe { *buffer.as_ptr().cast::<Handle>() };
        Ok(unsafe { EqualSid(ace.cast::<u8>().add(8).cast(), sid) } != 0)
    })();
    unsafe {
        LocalFree(sd);
    }
    checked
}
fn file_mode(file: &File, meta: &FileInfo) -> Result<u32, String> {
    Ok(if owner_only(file)? {
        if meta.attributes & 1 != 0 {
            0o400
        } else {
            0o600
        }
    } else {
        if meta.attributes & 1 != 0 {
            0o444
        } else {
            0o644
        }
    })
}
fn locked_snapshot(file: &File) -> Result<FileSnapshot, String> {
    let before = info(file)?;
    let mode = file_mode(file, &before)?;
    let size = ((before.size_high as u64) << 32) | before.size_low as u64;
    if size > MAX_BYTES as u64 {
        return Err("mutation capture limit".into());
    }
    let mut reader = file.try_clone().map_err(|e| e.to_string())?;
    reader.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    reader
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != size
        || !stable(&before, &info(file)?)
        || file_mode(file, &info(file)?)? != mode
    {
        return Err("mutation capture changed".into());
    }
    let (dev, inode) = identity(&before);
    let sha256 = crate::sha256::hex(&bytes);
    Ok(FileSnapshot {
        bytes,
        sha256,
        mode,
        dev,
        inode,
    })
}
fn set_readonly(file: &File, readonly: bool) -> Result<(), String> {
    #[repr(C)]
    struct Basic {
        created: i64,
        access: i64,
        write: i64,
        change: i64,
        attributes: u32,
    }
    let basic = Basic {
        created: 0,
        access: 0,
        write: 0,
        change: 0,
        attributes: if readonly { 1 } else { 0x80 },
    };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            0,
            (&basic as *const Basic).cast(),
            std::mem::size_of::<Basic>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(())
}
/// Rename the open file within its pinned parent without replacing any destination.
fn publish_staged(file: &File, leaf: &str) -> Result<(), String> {
    #[repr(C)]
    struct Rename {
        flags: u32,
        root: Handle,
        length: u32,
        name: [u16; 260],
    }
    validate_component(leaf)?;
    // A validated component is at most 255 UTF-8 bytes and fits this UTF-16 buffer.
    // With RootDirectory null the native one-component name is relative to the open file.
    let mut rename = Rename {
        flags: 0,
        root: null_mut(),
        length: 0,
        name: [0; 260],
    };
    for (out, unit) in rename.name.iter_mut().zip(leaf.encode_utf16()) {
        *out = unit;
        rename.length += 2;
    }
    let mut ios = IoStatus {
        status: 0,
        information: 0,
    };
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut ios,
            (&mut rename as *mut Rename).cast(),
            std::mem::size_of::<Rename>() as u32,
            10,
        ) // FileRenameInformation
    };
    if status < 0 {
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(format!(
            "Cannot publish staged file: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ));
    }
    Ok(())
}

fn delete_on_close(file: &File) -> Result<(), String> {
    let disposition = 1u8;
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            4,
            (&disposition as *const u8).cast(),
            1,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(())
}

/// Validate a single local Windows component before making native paths.
pub fn validate_component(s: &str) -> Result<(), String> {
    if s.is_empty()
        || s.len() > 255
        || s.ends_with(['.', ' '])
        || s.chars().any(|c| c < ' ' || ":\\/*?<>|\"".contains(c))
    {
        return Err("ambiguous Windows path segment rejected".into());
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CLOCK$", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&&stem[3..]))
    {
        return Err("reserved Windows device name rejected".into());
    }
    Ok(())
}
fn relative(path: &str, mutation: bool) -> Result<Vec<&str>, String> {
    crate::contract::validate_path_syntax(path, mutation)?;
    relative_segments(path)
}
fn relative_segments(path: &str) -> Result<Vec<&str>, String> {
    let parts: Vec<_> = path.split('/').collect();
    for p in &parts {
        validate_component(p)?;
    }
    Ok(parts)
}

pub(crate) struct SecurityDescriptor(Handle);
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
impl SecurityDescriptor {
    fn private() -> Result<Self, String> {
        let mut raw = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut raw) } == 0 {
            return Err(last_error());
        }
        let token = unsafe { File::from_raw_handle(raw) };
        let mut len = 0;
        unsafe {
            GetTokenInformation(token.as_raw_handle(), 1, null_mut(), 0, &mut len);
        }
        if len < 8 || len > 16384 {
            return Err("invalid token user size".into());
        }
        let mut data = vec![0usize; (len as usize).div_ceil(std::mem::size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                1,
                data.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        } == 0
        {
            return Err(last_error());
        }
        let sid = unsafe { *(data.as_ptr().cast::<Handle>()) };
        let mut string = null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut string) } == 0 {
            return Err(last_error());
        }
        let mut slen = 0;
        unsafe {
            while *string.add(slen) != 0 {
                slen += 1;
            }
        }
        let value = String::from_utf16(unsafe { std::slice::from_raw_parts(string, slen) })
            .map_err(|_| "invalid user SID")?;
        unsafe {
            LocalFree(string.cast());
        }
        let sddl = wide(&format!("D:P(A;OICI;FA;;;{value})"));
        let mut result = null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut result,
                null_mut(),
            )
        } == 0
        {
            return Err(last_error());
        }
        Ok(Self(result))
    }
}

fn nt_open(
    parent: &File,
    name: &str,
    directory: bool,
    disposition: u32,
    writable: bool,
    descriptor: Option<&SecurityDescriptor>,
) -> Result<Option<File>, String> {
    nt_open_extra(
        parent,
        name,
        directory,
        disposition,
        writable,
        descriptor,
        0,
    )
}
fn nt_open_extra(
    parent: &File,
    name: &str,
    directory: bool,
    disposition: u32,
    writable: bool,
    descriptor: Option<&SecurityDescriptor>,
    extra: u32,
) -> Result<Option<File>, String> {
    validate_component(name)?;
    let mut text: Vec<u16> = name.encode_utf16().collect();
    let mut unicode = UnicodeString {
        length: (text.len() * 2) as u16,
        maximum_length: (text.len() * 2) as u16,
        buffer: text.as_mut_ptr(),
    };
    let mut attrs = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root: parent.as_raw_handle(),
        name: &mut unicode,
        attributes: 0x40 | 0x1000,
        security_descriptor: descriptor.map_or(null_mut(), |s| s.0),
        security_qos: null_mut(),
    };
    let mut ios = IoStatus {
        status: 0,
        information: 0,
    };
    let mut handle = null_mut();
    let options = SYNC | OPEN_REPARSE | if directory { DIRECTORY } else { NON_DIRECTORY };
    // Directories must share write so filesystem enumeration and independent
    // selected reads coexist; never share delete. File bytes are never shared
    // for writing while snapshots or mutations are in progress.
    let access = READ | SYNCHRONIZE | if writable { WRITE } else { 0 } | extra;
    let share = if directory { 1 | 2 } else { 1 };
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &mut attrs,
            &mut ios,
            null_mut(),
            0x80,
            share,
            disposition,
            options,
            null_mut(),
            0,
        )
    };
    if status < 0 {
        let code = unsafe { RtlNtStatusToDosError(status) };
        if code == 2 || code == 3 {
            return Ok(None);
        }
        return Err(format!(
            "NT rooted open failed: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ));
    }
    let file = unsafe { File::from_raw_handle(handle) };
    let meta = info(&file)?;
    if ((meta.attributes & 0x10) != 0) != directory {
        return Err("object type mismatch".into());
    }
    if !directory && meta.links != 1 {
        return Err("multi-link file rejected".into());
    }
    Ok(Some(file))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub mode: u32,
    pub dev: u64,
    pub inode: u64,
}
#[derive(Debug)]
pub struct Root {
    pub(crate) path: PathBuf,
    pub(crate) fd: File,
    pub(crate) dev: u64,
    pub(crate) inode: u64,
    // Hold every ancestor: a directory cannot be renamed or replaced while
    // any rooted operation is using it, including volume-to-root traversal.
    _ancestors: Vec<File>,
}
// Windows canonicalize() returns a verbatim local drive path.
pub(crate) fn local_drive_path(path: &Path) -> Result<&Path, String> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => Ok(path),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_)) => {
            let text = path
                .to_str()
                .and_then(|text| text.strip_prefix(r"\\?\"))
                .ok_or("invalid verbatim drive path")?;
            Ok(Path::new(text))
        }
        _ => Err("only local drive paths accepted".into()),
    }
}

impl Root {
    pub fn open(path: &Path) -> Result<Self, String> {
        let path = local_drive_path(path)?;
        let mut components = path.components();
        let drive = match components.next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d) => d,
                _ => return Err("only local drive paths accepted".into()),
            },
            _ => return Err("absolute local drive path required".into()),
        };
        if !matches!(components.next(), Some(Component::RootDir)) {
            return Err("absolute local drive path required".into());
        }
        let raw = path.to_str().ok_or("invalid Unicode root")?;
        if raw.contains('\0')
            || raw.contains('/')
            || raw.ends_with('\\')
            || raw
                .split('\\')
                .skip(1)
                .any(|p| p.is_empty() || p == "." || p == "..")
        {
            return Err("noncanonical root rejected".into());
        }
        let parts: Vec<_> = components
            .map(|c| match c {
                Component::Normal(n) => n.to_str().ok_or("invalid Unicode component".to_string()),
                _ => Err("noncanonical component rejected".into()),
            })
            .collect::<Result<_, _>>()?;
        if parts.is_empty() {
            return Err("drive root cannot be a project".into());
        }
        let volume = wide(&format!("{}:\\", drive as char));
        let handle = unsafe {
            CreateFileW(
                volume.as_ptr(),
                READ,
                1 | 2,
                null(),
                3,
                0x0200_0000 | 0x0020_0000,
                null_mut(),
            )
        };
        if handle as isize == -1 {
            return Err(last_error());
        }
        let mut current = unsafe { File::from_raw_handle(handle) };
        info(&current)?;
        let mut ancestors = Vec::new();
        for part in parts {
            let next =
                nt_open(&current, part, true, 1, false, None)?.ok_or("missing root component")?;
            ancestors.push(current);
            current = next;
        }
        let meta = info(&current)?;
        let (dev, inode) = identity(&meta);
        Ok(Self {
            path: path.to_path_buf(),
            fd: current,
            dev,
            inode,
            _ancestors: ancestors,
        })
    }
    pub(crate) fn verify_visible_root(&self) -> Result<(), String> {
        let reopened = Self::open(&self.path)?;
        if reopened.dev != self.dev || reopened.inode != self.inode {
            return Err("root identity drift".into());
        }
        let held = info(&self.fd)?;
        if identity(&held) != (self.dev, self.inode) {
            return Err("held root identity drift".into());
        }
        Ok(())
    }
    fn parent(&self, parts: &[&str]) -> Result<Option<(File, Vec<File>)>, String> {
        let mut current = self.fd.try_clone().map_err(|e| e.to_string())?;
        let mut pins = Vec::new();
        for part in parts {
            let Some(next) = nt_open(&current, part, true, 1, false, None)? else {
                return Ok(None);
            };
            pins.push(current);
            current = next;
        }
        Ok(Some((current, pins)))
    }
    pub fn read(&self, path: &str, max_bytes: usize) -> Result<Option<FileSnapshot>, String> {
        if max_bytes == 0 || max_bytes > MAX_BYTES {
            return Err("invalid read limit".into());
        }
        let parts = relative(path, false)?;
        self.verify_visible_root()?;
        let Some((parent, _pins)) = self.parent(&parts[..parts.len() - 1])? else {
            return Ok(None);
        };
        let Some(mut file) = nt_open(&parent, parts[parts.len() - 1], false, 1, false, None)?
        else {
            return Ok(None);
        };
        let before = info(&file)?;
        let mode = file_mode(&file, &before)?;
        let size = ((before.size_high as u64) << 32) | before.size_low as u64;
        if size > max_bytes as u64 {
            return Err("read byte limit exceeded".into());
        }
        let mut bytes = Vec::with_capacity(size as usize);
        (&mut file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let after = info(&file)?;
        if bytes.len() > max_bytes
            || !stable(&before, &after)
            || bytes.len() as u64 != size
            || file_mode(&file, &after)? != mode
        {
            return Err("file changed during read".into());
        }
        let reopened = nt_open(&parent, parts[parts.len() - 1], false, 1, false, None)?
            .ok_or("file disappeared")?;
        if !stable(&before, &info(&reopened)?) {
            return Err("visible leaf drift".into());
        }
        self.verify_visible_root()?;
        let (dev, inode) = identity(&after);
        let sha256 = crate::sha256::hex(&bytes);
        #[cfg(feature = "study-public-inputs")]
        crate::contract::verify_study_public_input(path, &sha256)?;
        Ok(Some(FileSnapshot {
            bytes,
            sha256,
            mode,
            dev,
            inode,
        }))
    }
    pub fn ensure_private_directory(&self, path: &str) -> Result<(), String> {
        crate::contract::validate_private_directory_path(path)?;
        let parts = relative_segments(path)?;
        self.verify_visible_root()?;
        let (parent, _pins) = self
            .parent(&parts[..parts.len() - 1])?
            .ok_or("missing directory parent")?;
        let sd = SecurityDescriptor::private()?;
        let dir = nt_open(&parent, parts[parts.len() - 1], true, 3, false, Some(&sd))?
            .ok_or("directory creation failed")?;
        if !owner_only(&dir)? {
            return Err("private directory ACL is not protected owner-only".into());
        }
        self.verify_visible_root()
    }
    pub fn create_private_child(&self, name: &str) -> Result<Root, String> {
        validate_component(name)?;
        self.verify_visible_root()?;
        let sd = SecurityDescriptor::private()?;
        let created = nt_open(&self.fd, name, true, 2, false, Some(&sd))?
            .ok_or("private directory creation failed")?;
        let child = Self::open(&self.path.join(name))?;
        if identity(&info(&created)?) != (child.dev, child.inode) {
            return Err("created private directory drift".into());
        }
        self.verify_visible_root()?;
        Ok(child)
    }
    pub fn create(&self, path: &str, bytes: &[u8], mode: u32) -> Result<FileSnapshot, String> {
        self.create_inner(path, bytes, mode, true)
    }
    pub(crate) fn create_selected(
        &self,
        path: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<FileSnapshot, String> {
        self.create_inner(path, bytes, mode, false)
    }
    fn create_inner(
        &self,
        path: &str,
        bytes: &[u8],
        mode: u32,
        mutation: bool,
    ) -> Result<FileSnapshot, String> {
        self.create_with_writer(path, bytes, mode, mutation, |file| file.write_all(bytes))
    }

    fn create_with_writer(
        &self,
        path: &str,
        bytes: &[u8],
        mode: u32,
        mutation: bool,
        write: impl FnOnce(&mut File) -> std::io::Result<()>,
    ) -> Result<FileSnapshot, String> {
        if bytes.len() > MAX_BYTES || ![0o400, 0o444, 0o600, 0o644].contains(&mode) {
            return Err("Windows create requires <=4MiB and mode0400/0444/0600/0644".into());
        }
        let parts = relative(path, mutation)?;
        if mutation
            && parts
                .iter()
                .any(|s| s.eq_ignore_ascii_case("agents.md") || s.eq_ignore_ascii_case("license"))
        {
            return Err("protected path".into());
        }
        self.verify_visible_root()?;
        let (parent, _pins) = self
            .parent(&parts[..parts.len() - 1])?
            .ok_or("missing file parent")?;
        let sd = if mode == 0o400 || mode == 0o600 {
            Some(SecurityDescriptor::private()?)
        } else {
            None
        };
        let leaf = parts[parts.len() - 1];
        let count = CREATE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stage = format!(".sky-create-{}-{count}.tmp", std::process::id());
        if stage.eq_ignore_ascii_case(leaf) {
            return Err("Reserved source staging name".into());
        }
        let mut file = nt_open_extra(&parent, &stage, false, 2, true, sd.as_ref(), DELETE)?
            .ok_or("stage creation failed")?;
        let mut readonly = false;
        let result = (|| {
            write(&mut file).map_err(|e| e.to_string())?;
            if mode & 0o200 == 0 {
                set_readonly(&file, true)?;
                readonly = true;
            }
            file.sync_all().map_err(|e| e.to_string())?;
            let snapshot = locked_snapshot(&file)?;
            if snapshot.bytes != bytes || snapshot.mode != mode || info(&file)?.links != 1 {
                return Err("Staged content, access mode or link count changed".into());
            }
            #[cfg(feature = "study-public-inputs")]
            crate::contract::verify_study_public_input(path, &snapshot.sha256)?;
            self.verify_visible_root()?;
            publish_staged(&file, leaf)?;
            Ok(snapshot)
        })();
        if let Err(error) = &result {
            let cleanup = (|| {
                if readonly {
                    set_readonly(&file, false)?;
                }
                delete_on_close(&file)
            })();
            if let Err(cleanup) = cleanup {
                return Err(format!(
                    "{error}; could not remove stage '{stage}': {cleanup}"
                ));
            }
        }
        result
    }
    pub(crate) fn verify_private_acl(&self) -> Result<(), String> {
        self.verify_visible_root()?;
        if !owner_only(&self.fd)? {
            return Err("private root ACL is not protected owner-only".into());
        }
        Ok(())
    }
    pub(crate) fn directory_names(&self) -> Result<Vec<String>, String> {
        self.verify_visible_root()?;
        let mut names = Vec::new();
        for entry in
            std::fs::read_dir(&self.path).map_err(|_| "private directory enumeration failed")?
        {
            let name = entry
                .map_err(|_| "private directory entry failed")?
                .file_name()
                .into_string()
                .map_err(|_| "non-Unicode directory name")?;
            validate_component(&name)?;
            names.push(name);
            if names.len() > 8192 {
                return Err("private tree entries exceeded".into());
            }
        }
        self.verify_visible_root()?;
        Ok(names)
    }
    pub fn replace(
        &self,
        path: &str,
        expected: &str,
        bytes: &[u8],
    ) -> Result<FileSnapshot, String> {
        self.replace_inner(path, expected, None, bytes)
    }
    pub(crate) fn replace_captured(
        &self,
        path: &str,
        expected: &FileSnapshot,
        bytes: &[u8],
    ) -> Result<FileSnapshot, String> {
        self.replace_inner(path, &expected.sha256, Some(expected), bytes)
    }
    fn replace_inner(
        &self,
        path: &str,
        expected: &str,
        captured: Option<&FileSnapshot>,
        bytes: &[u8],
    ) -> Result<FileSnapshot, String> {
        // This admitted research backend provides exclusive in-place workspace
        // updates. It does not claim crash-atomic POSIX rename semantics and
        // never applies a package to the original source project.
        self.require_workspace_mutation()?;
        if bytes.len() > MAX_BYTES {
            return Err("replace size limit".into());
        }
        let parts = relative(path, true)?;
        if parts
            .iter()
            .any(|s| s.eq_ignore_ascii_case("agents.md") || s.eq_ignore_ascii_case("license"))
        {
            return Err("protected mutation path".into());
        }
        self.verify_visible_root()?;
        let (parent, _pins) = self
            .parent(&parts[..parts.len() - 1])?
            .ok_or("replace parent missing")?;
        let mut file = nt_open(&parent, parts[parts.len() - 1], false, 1, true, None)?
            .ok_or("replace target absent")?;
        let before = locked_snapshot(&file)?;
        if before.sha256 != expected || captured.is_some_and(|e| e != &before) {
            return Err("stale replace target".into());
        }
        let rewrite = |file: &mut File, data: &[u8]| -> Result<(), String> {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            file.set_len(0).map_err(|e| e.to_string())?;
            file.write_all(data).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        };
        if let Err(error) = rewrite(&mut file, bytes) {
            if rewrite(&mut file, &before.bytes).is_err()
                || locked_snapshot(&file).ok().as_ref() != Some(&before)
            {
                return Err("WINDOWS_PRIVATE_WORKSPACE_INDETERMINATE".into());
            }
            return Err(format!("workspace write failed and rolled back: {error}"));
        }
        let captured = locked_snapshot(&file)?;
        if captured.bytes != bytes
            || captured.mode != before.mode
            || captured.dev != before.dev
            || captured.inode != before.inode
        {
            return Err("WINDOWS_PRIVATE_WORKSPACE_INDETERMINATE".into());
        }
        drop(file);
        let visible = self.read(path, MAX_BYTES)?.ok_or("replace result absent")?;
        if visible != captured {
            return Err("replace result drift".into());
        }
        Ok(visible)
    }
    fn require_workspace_mutation(&self) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|_| "BETA_EXECUTABLE_PATH")?;
        let base = exe
            .parent()
            .and_then(|p| p.parent())
            .ok_or("BETA_INSTALL_PATH")?;
        // A Windows process may inherit a short or differently cased TEMP
        // path while Sky canonicalizes the run. Compare pinned directory
        // identities rather than spelling, without accepting reparse points.
        let runs = Self::open(&base.join("runs"))?;
        if self.path.file_name().and_then(|s| s.to_str()) != Some("workspace")
            || !self
                ._ancestors
                .iter()
                .any(|dir| info(dir).is_ok_and(|meta| identity(&meta) == (runs.dev, runs.inode)))
        {
            return Err("WINDOWS_SOURCE_APPLY_UNSUPPORTED".into());
        }
        self.verify_private_acl()
    }
    pub fn remove(&self, path: &str, expected: &str) -> Result<(), String> {
        self.remove_inner(path, expected, None)
    }
    pub(crate) fn remove_captured(
        &self,
        path: &str,
        expected: &FileSnapshot,
    ) -> Result<(), String> {
        self.remove_inner(path, &expected.sha256, Some(expected))
    }
    fn remove_inner(
        &self,
        path: &str,
        expected: &str,
        captured: Option<&FileSnapshot>,
    ) -> Result<(), String> {
        if self.path.file_name().and_then(|s| s.to_str()) == Some("scratch")
            && path.starts_with("sky-oci-cancel-")
        {
            self.verify_private_acl()?;
        } else {
            self.require_workspace_mutation()?;
        }
        let parts = relative(path, true)?;
        self.verify_visible_root()?;
        if parts
            .iter()
            .any(|s| s.eq_ignore_ascii_case("agents.md") || s.eq_ignore_ascii_case("license"))
        {
            return Err("protected mutation path".into());
        }
        let (parent, _pins) = self
            .parent(&parts[..parts.len() - 1])?
            .ok_or("remove parent missing")?;
        let file = nt_open_extra(
            &parent,
            parts[parts.len() - 1],
            false,
            1,
            false,
            None,
            0x10000,
        )?
        .ok_or("remove target absent")?;
        let before = locked_snapshot(&file)?;
        if before.sha256 != expected
            || captured.is_some_and(|e| e != &before)
            || identity(&info(&file)?) != (before.dev, before.inode)
        {
            return Err("stale remove target".into());
        }
        delete_on_close(&file)?;
        drop(file);
        if self.read(path, MAX_BYTES)?.is_some() {
            return Err("remove visible result drift".into());
        }
        Ok(())
    }
    pub fn read_oci_machine_config(&self) -> Result<Option<FileSnapshot>, String> {
        Err("UNSUPPORTED_PLATFORM".into())
    }
    pub fn read_oci_connections(&self) -> Result<Option<FileSnapshot>, String> {
        Err("UNSUPPORTED_PLATFORM".into())
    }
}

// OCI identity/stage custody is an independent macOS-only mechanism. Native
// rooted file reads do not imply that it has been ported.
pub const STAGE_BOUNDS: &str = "STAGE_BOUNDS";
pub const INVALID_STAGE: &str = "INVALID_STAGE";
pub const STAGE_FAILED: &str = "STAGE_FAILED";
pub const STALE_STAGE: &str = "STALE_STAGE";
pub struct StageExpected<'a> {
    pub host_stage: &'a Path,
    pub host_uid: u32,
    pub host_gid: u32,
}
pub struct StageSnapshot;
pub fn read_stage_constraints(_: &StageExpected<'_>) -> Result<StageSnapshot, &'static str> {
    Err(STAGE_FAILED)
}
impl StageSnapshot {
    pub fn verify_current(&self) -> Result<(), &'static str> {
        Err(STALE_STAGE)
    }
    pub fn execution_authority(&self) -> bool {
        false
    }
}
pub const IDENTITY_BOUNDS: &str = "IDENTITY_BOUNDS";
pub const INVALID_IDENTITY: &str = "INVALID_IDENTITY";
pub const IDENTITY_FAILED: &str = "IDENTITY_FAILED";
pub const STALE_IDENTITY: &str = "STALE_IDENTITY";
pub struct IdentityExpected<'a> {
    pub home: &'a Path,
    pub host_uid: u32,
    pub host_gid: u32,
}
pub struct IdentitySnapshot;
pub fn read_identity_constraints(
    _: &IdentityExpected<'_>,
) -> Result<IdentitySnapshot, &'static str> {
    Err(IDENTITY_FAILED)
}
impl IdentitySnapshot {
    pub fn verify_current(&self) -> Result<(), &'static str> {
        Err(STALE_IDENTITY)
    }
    pub fn execution_authority(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod create_tests {
    use super::*;

    #[test]
    fn partial_stage_write_leaves_destination_available_for_retry() {
        let base = std::env::var_os("SKY_WINDOWS_NATIVE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("sky-create-failure-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let root = Root::open(&path).unwrap();
        let error = root
            .create_with_writer("result.txt", b"complete", 0o600, true, |file| {
                file.write_all(b"part")?;
                Err(std::io::Error::other("simulated write failure"))
            })
            .unwrap_err();
        assert!(error.contains("simulated write failure"));
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
        let complete = root.create("result.txt", b"complete", 0o600).unwrap();
        assert_eq!(root.read("result.txt", 64).unwrap(), Some(complete));
        assert!(root.create("result.txt", b"other", 0o400).is_err());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
        assert_eq!(std::fs::read(path.join("result.txt")).unwrap(), b"complete");
        drop(root);
        std::fs::remove_dir_all(path).unwrap();
    }
}

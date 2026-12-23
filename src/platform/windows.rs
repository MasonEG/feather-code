//! Windows stand-ins for the Unix calls the app is written against. There are no file modes, owners or signals here:
//! files look like 0644 and belong to the user, and any signal ends the process and what it started.

use std::collections::BTreeMap;
use std::ffi::{c_void, OsStr};
use std::fs::Metadata;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::{Shutdown, TcpStream};
use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hide_console(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// std only finds `.exe` files by a bare name, but npm installs `.cmd` launchers.
pub fn resolve(program: &OsStr) -> PathBuf {
    let p = Path::new(program);
    if p.components().count() != 1 || p.extension().is_some() {
        return p.into();
    }
    std::env::var_os("PATH")
        .and_then(|dirs| std::env::split_paths(&dirs).find_map(|d| super::program_file(&d.join(p))))
        .unwrap_or_else(|| p.into())
}

/// A group is made once the process runs, see `adopt_group`.
pub fn own_group(_: &mut Command) {}

/// A program of Windows itself, by full path, so that nothing in the current folder can take its place.
pub fn system32(name: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("System32")
        .join(name)
}

/// `sh.exe`: on PATH, or in the Git for Windows folder that `git.exe` on PATH belongs to.
pub fn git_shell() -> PathBuf {
    let dirs = || {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let on_path = |name: &str| {
        dirs()
            .into_iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    };
    on_path("sh.exe")
        .or_else(|| {
            // <Git>\cmd\git.exe or <Git>\bin\git.exe
            let sh = on_path("git.exe")?.parent()?.parent()?.join(r"bin\sh.exe");
            sh.is_file().then_some(sh)
        })
        .unwrap_or_else(|| "sh.exe".into())
}

pub fn without_verbatim_prefix(p: PathBuf) -> PathBuf {
    let Some(s) = p.to_str() else { return p };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        // Longer paths only work with the prefix.
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') && rest.len() < 248 => rest.into(),
        _ => p,
    }
}

// ---------------------------------------------------------------- files

pub trait OsStrExt {
    fn as_bytes(&self) -> &[u8];
    fn from_bytes(bytes: &[u8]) -> &OsStr;
}

impl OsStrExt for OsStr {
    fn as_bytes(&self) -> &[u8] {
        self.as_encoded_bytes()
    }
    /// git keeps names in UTF-8 on Windows. Any other name cannot exist here, so it becomes one that never does.
    fn from_bytes(bytes: &[u8]) -> &OsStr {
        OsStr::new(std::str::from_utf8(bytes).unwrap_or("<not a valid name>"))
    }
}

pub fn git_bytes(rel: &Path) -> std::borrow::Cow<'_, [u8]> {
    rel.to_string_lossy().replace('\\', "/").into_bytes().into()
}

pub trait MetadataExt {
    fn mode(&self) -> u32;
    fn uid(&self) -> u32;
}

impl MetadataExt for Metadata {
    fn mode(&self) -> u32 {
        if self.is_dir() {
            0o755
        } else {
            0o644
        }
    }
    fn uid(&self) -> u32 {
        geteuid()
    }
}

pub fn geteuid() -> u32 {
    0
}

/// New files get the access rules of their folder. The app's private ones are in the user's profile, which other
/// users cannot read.
pub trait OpenOptionsExt {
    fn mode(&mut self, mode: u32) -> &mut Self;
}

impl OpenOptionsExt for std::fs::OpenOptions {
    fn mode(&mut self, _: u32) -> &mut Self {
        self
    }
}

pub trait DirBuilderExt {
    fn mode(&mut self, mode: u32) -> &mut Self;
}

impl DirBuilderExt for std::fs::DirBuilder {
    fn mode(&mut self, _: u32) -> &mut Self {
        self
    }
}

pub fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}

pub fn set_file_mode(_: &std::fs::File, _: u32) -> Result<()> {
    Ok(())
}

pub fn can_write_dir(dir: &Path) -> std::result::Result<bool, String> {
    Ok(dir.is_dir())
}

/// Needs developer mode or an administrator; without either the caller gets the error.
pub fn symlink(to: &OsStr, at: &Path) -> Result<()> {
    if at.parent().is_some_and(|d| d.join(to).is_dir()) {
        std::os::windows::fs::symlink_dir(to, at)
    } else {
        std::os::windows::fs::symlink_file(to, at)
    }
}

pub type FileStamp = ();

/// Windows has no change time that a program cannot set, so what a file held is never assumed.
pub fn file_stamp(_: &Metadata) -> Option<(FileStamp, i64)> {
    None
}

// ---------------------------------------------------------------- processes

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
    fn GetProcessTimes(
        handle: Handle,
        created: *mut u64,
        exited: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn TerminateJobObject(job: Handle, code: u32) -> i32;
    fn QueryInformationJobObject(
        job: Handle,
        class: i32,
        info: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> i32;
}

/// A job object: what a process group is on Unix. Everything the first process starts is in it, whoever its parent is.
struct Job(Handle);

// SAFETY: a handle may be used from any thread.
unsafe impl Send for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Job {
    /// How many of its processes still run.
    fn running(&self) -> u32 {
        const BASIC_ACCOUNTING: i32 = 1;
        // JOBOBJECT_BASIC_ACCOUNTING_INFORMATION: four 64-bit times, then faults, total, active and ended processes.
        let mut info = [0u64; 6];
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                BASIC_ACCOUNTING,
                info.as_mut_ptr().cast(),
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            0
        } else {
            info[5] as u32
        }
    }
}

/// By the id of the process each was made for. That id stays taken as long as its `Child` is kept.
static JOBS: Mutex<BTreeMap<u32, Job>> = Mutex::new(BTreeMap::new());

/// Call right after starting a process that `own_group` was used for, and `release_group` once it was waited for.
pub fn adopt_group(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    let job = Job(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
    if !job.0.is_null() && unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } != 0 {
        JOBS.lock().unwrap().insert(child.id(), job);
    }
}

pub fn release_group(leader: u32) {
    JOBS.lock().unwrap().remove(&leader);
}

struct Process(Handle);

impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn open(pid: u32) -> Option<Self> {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const QUERY_LIMITED: u32 = 0x1000;
        let h = unsafe { OpenProcess(SYNCHRONIZE | QUERY_LIMITED, 0, pid) };
        (!h.is_null()).then_some(Self(h))
    }

    fn running(&self) -> bool {
        const WAIT_TIMEOUT: u32 = 0x102;
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }
}

pub fn process_exists(pid: u32) -> bool {
    Process::open(pid).is_some_and(|p| p.running())
}

pub fn group_exists(leader: u32) -> bool {
    match JOBS.lock().unwrap().get(&leader) {
        Some(job) => job.running() > 0,
        None => process_exists(leader),
    }
}

pub fn process_start(pid: u32) -> Option<u64> {
    let p = Process::open(pid).filter(Process::running)?;
    let (mut created, mut other) = (0u64, [0u64; 3]);
    let [exited, kernel, user] = &mut other;
    let ok = unsafe { GetProcessTimes(p.0, &mut created, exited, kernel, user) };
    (ok != 0).then_some(created)
}

/// Blocks until the process has exited and returns its status.
pub fn wait_for_process(pid: u32) -> Option<i32> {
    let p = Process::open(pid)?;
    let mut code = 0u32;
    unsafe {
        WaitForSingleObject(p.0, u32::MAX);
        (GetExitCodeProcess(p.0, &mut code) != 0).then_some(code as i32)
    }
}

/// Ends the process and those below it whose parents still run, whatever `sig` is: there is no way to ask nicely.
pub fn signal_process(pid: u32, _sig: i32) {
    if !process_exists(pid) {
        return;
    }
    let _ = super::command(system32("taskkill.exe"))
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

pub fn signal_group(leader: u32, sig: i32) {
    if let Some(job) = JOBS.lock().unwrap().get(&leader) {
        unsafe { TerminateJobObject(job.0, 1) };
        return;
    }
    signal_process(leader, sig);
}

// ---------------------------------------------------------------- local sockets

/// Windows 10 and later have Unix sockets, but std has no type for them. Once connected, a socket of any kind reads,
/// writes and closes alike, so std's TCP type does the rest. Except that a shutdown does not end a read that already
/// waits, as it does on Unix, so reads look every now and then whether one happened.
#[derive(Debug)]
pub struct UnixStream {
    socket: TcpStream,
    /// Shared by all clones.
    closed: Arc<AtomicBool>,
}
pub struct UnixListener(OwnedSocket);

#[repr(C)]
struct SockaddrUn {
    family: u16,
    path: [u8; 108],
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(version: u16, data: *mut c_void) -> i32;
    fn WSASocketW(
        family: i32,
        kind: i32,
        protocol: i32,
        info: *const c_void,
        group: u32,
        flags: u32,
    ) -> RawSocket;
    fn bind(socket: RawSocket, addr: *const SockaddrUn, len: i32) -> i32;
    fn listen(socket: RawSocket, backlog: i32) -> i32;
    fn accept(socket: RawSocket, addr: *mut c_void, len: *mut i32) -> RawSocket;
    fn connect(socket: RawSocket, addr: *const SockaddrUn, len: i32) -> i32;
    fn WSAGetLastError() -> i32;
    fn WSAPoll(sockets: *mut PollFd, count: u32, millis: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    socket: RawSocket,
    events: i16,
    returned: i16,
}

const AF_UNIX: u16 = 1;

fn socket_error() -> Error {
    Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

fn owned(socket: RawSocket) -> Result<OwnedSocket> {
    if socket == RawSocket::MAX {
        return Err(socket_error());
    }
    // SAFETY: just returned by Winsock and nobody else has it.
    Ok(unsafe { OwnedSocket::from_raw_socket(socket) })
}

fn new_socket() -> Result<OwnedSocket> {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        // WSADATA is about 400 bytes; u64 for its alignment. A failure shows in the call below.
        let mut data = [0u64; 64];
        unsafe { WSAStartup(0x0202, data.as_mut_ptr().cast()) };
    });
    const SOCK_STREAM: i32 = 1;
    const OVERLAPPED: u32 = 1;
    const NO_INHERIT: u32 = 0x80;
    owned(unsafe {
        WSASocketW(
            AF_UNIX.into(),
            SOCK_STREAM,
            0,
            std::ptr::null(),
            0,
            OVERLAPPED | NO_INHERIT,
        )
    })
}

fn address(path: &Path) -> Result<SockaddrUn> {
    let p = path
        .to_str()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "socket path is not valid text"))?;
    let mut a = SockaddrUn {
        family: AF_UNIX,
        path: [0; 108],
    };
    if p.len() >= a.path.len() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "socket path is too long",
        ));
    }
    a.path[..p.len()].copy_from_slice(p.as_bytes());
    Ok(a)
}

fn check(result: i32) -> Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(socket_error())
    }
}

const ADDRESS_LEN: i32 = std::mem::size_of::<SockaddrUn>() as i32;

impl UnixStream {
    fn new(socket: OwnedSocket) -> Self {
        Self {
            socket: socket.into(),
            closed: Default::default(),
        }
    }
    pub fn connect(path: impl AsRef<Path>) -> Result<Self> {
        let (a, s) = (address(path.as_ref())?, new_socket()?);
        check(unsafe { connect(s.as_raw_socket(), &a, ADDRESS_LEN) })?;
        Ok(Self::new(s))
    }
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            socket: self.socket.try_clone()?,
            closed: self.closed.clone(),
        })
    }
    pub fn shutdown(&self, how: Shutdown) -> Result<()> {
        if how != Shutdown::Write {
            self.closed.store(true, Ordering::Release);
        }
        self.socket.shutdown(how)
    }
}

impl Read for UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        const POLLIN: i16 = 0x300;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            let mut p = PollFd {
                socket: self.socket.as_raw_socket(),
                events: POLLIN,
                returned: 0,
            };
            match unsafe { WSAPoll(&mut p, 1, 200) } {
                0 => {}
                n if n < 0 => return Err(socket_error()),
                _ => return self.socket.read(buf),
            }
        }
    }
}

impl Write for UnixStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.socket.write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl UnixListener {
    pub fn bind(path: impl AsRef<Path>) -> Result<Self> {
        let (a, s) = (address(path.as_ref())?, new_socket()?);
        check(unsafe { bind(s.as_raw_socket(), &a, ADDRESS_LEN) })?;
        check(unsafe { listen(s.as_raw_socket(), 128) })?;
        Ok(Self(s))
    }
    pub fn incoming(&self) -> impl Iterator<Item = Result<UnixStream>> + '_ {
        std::iter::repeat_with(|| {
            let s = unsafe {
                accept(
                    self.0.as_raw_socket(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            owned(s).map(UnixStream::new)
        })
    }
}

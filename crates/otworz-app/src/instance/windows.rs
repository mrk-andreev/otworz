//! The per-user endpoint on Windows: a named pipe that only the user may open, and a
//! lock file and the pipe's name in a directory of the user's own (ADR-0014).
//!
//! The lock decides who the instance is, as on Unix. The instance then creates a pipe
//! with a random name that nobody has yet (`FILE_FLAG_FIRST_PIPE_INSTANCE`), and writes
//! that name into the directory. Pipe names are global to the machine, but another user
//! can neither take the name first nor read it, and the pipe's access list keeps them
//! out anyway.
//!
//! Not yet run on Windows: only compiled for it (docs/roadmap.md).

use std::fs::{File, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_PIPE_CONNECTED, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::message::{self, CLOSED, OPENED, OTHER_VERSION, Received};
use super::{OpenCommand, Role};

const LOCK: &str = "instance.lock";
/// Holds the name of the pipe, written by the instance once the pipe exists.
const NAME: &str = "instance.pipe";

/// How long to try before showing a window anyway.
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(10);
/// Replies are single bytes, so writing them never waits for the invocation.
const BUFFER: u32 = 4096;
/// From `Win32::System::SystemServices`, a large module for one number.
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

#[derive(Debug)]
pub struct Instance {
    /// The pipe instance that the next invocation connects to.
    pipe: File,
    name: Vec<u16>,
    security: Security,
    /// Held until the process ends.
    lock: File,
}

/// The directory for the lock and the pipe's name. It is in the user's profile, which
/// other users cannot read.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
        .join("Otworz");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Hands `command` to the running instance, or makes this process the instance. See the
/// Unix version for `start_instance`.
pub fn claim(
    dir: &Path,
    command: &OpenCommand,
    mut start_instance: impl FnMut() -> io::Result<()>,
) -> Role {
    let message = match message::encode(command) {
        Ok(message) => message,
        Err(e) => return Role::Alone(e.to_string()),
    };
    let start = Instant::now();
    let mut started = !command.wait;
    loop {
        let problem = match connect(dir) {
            Ok(pipe) => match hand_over(pipe, message.clone(), command.wait) {
                Ok(Reply::Done) => return Role::HandedOver,
                Ok(Reply::Lost) => return Role::Lost,
                Ok(Reply::OtherVersion) => {
                    return Role::Alone("another version of otworz is running".to_owned());
                }
                // It may be quitting. Then its place is free soon.
                Err(e) => e,
            },
            Err(_) if !started => {
                started = true;
                match start_instance() {
                    Ok(()) => io::ErrorKind::WouldBlock.into(),
                    Err(e) => {
                        eprintln!("otworz: --wait lasts until otworz quits: {e}");
                        continue;
                    }
                }
            }
            Err(_) => match listen(dir) {
                Ok(Some(instance)) => return Role::Instance(instance),
                // Another process is starting, or the pipe is busy with another
                // invocation.
                Ok(None) => io::ErrorKind::WouldBlock.into(),
                Err(e) => return Role::Alone(e.to_string()),
            },
        };
        if start.elapsed() >= PATIENCE {
            return Role::Alone(format!("the running otworz does not answer: {problem}"));
        }
        thread::sleep(RETRY);
    }
}

/// Makes this process the instance, without files of its own. `None` if another
/// process is the instance already.
pub fn instance_only(dir: &Path) -> io::Result<Option<Instance>> {
    listen(dir)
}

/// Connects to the pipe that the directory names.
#[allow(unsafe_code)]
fn connect(dir: &Path) -> io::Result<File> {
    let name = std::fs::read_to_string(dir.join(NAME))?;
    let name = wide(name.as_ref());
    // SAFETY: `name` ends with a NUL and outlives the call. The other pointers are null,
    // which the function allows.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            // The instance must not act as this user, only know who it is.
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut(),
        )
    };
    owned(handle)
}

/// `None` if another process holds the lock.
fn listen(dir: &Path) -> io::Result<Option<Instance>> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let security = Security::current_user()?;
    for _ in 0..100 {
        let name = random_name();
        match create_pipe(&wide(name.as_ref()), &security, true) {
            Ok(pipe) => {
                // Whoever wrote the name before is gone, because this process has the
                // lock. Until the name is complete, invocations fail to connect and try
                // again.
                std::fs::write(dir.join(NAME), &name)?;
                return Ok(Some(Instance {
                    pipe,
                    name: wide(name.as_ref()),
                    security,
                    lock,
                }));
            }
            // Someone has a pipe of that name.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// A name nobody can guess: `RandomState` gets its keys from the system.
fn random_name() -> String {
    let a = RandomState::new().hash_one(std::process::id());
    let b = RandomState::new().hash_one(Instant::now());
    format!(r"\\.\pipe\otworz-{a:016x}{b:016x}")
}

#[allow(unsafe_code)]
fn create_pipe(name: &[u16], security: &Security, first: bool) -> io::Result<File> {
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.descriptor(),
        bInheritHandle: 0,
    };
    // SAFETY: `name` ends with a NUL. `attributes` and the descriptor it points to
    // outlive the call.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &raw const attributes,
        )
    };
    owned(handle)
}

#[allow(unsafe_code)]
fn owned(handle: HANDLE) -> io::Result<File> {
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is valid and nothing else owns it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// An access list that allows the current user everything and nobody else anything.
struct Security {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    /// The descriptor points here. `u64`s, because an ACL must be aligned.
    _acl: Vec<u64>,
}

impl std::fmt::Debug for Security {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Security(current user only)")
    }
}

// SAFETY: nothing in it is tied to a thread; it is only read after it is made.
#[allow(unsafe_code)]
unsafe impl Send for Security {}

impl Security {
    #[allow(unsafe_code)]
    fn current_user() -> io::Result<Self> {
        let check = |ok: i32| {
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        };
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `token` is a valid place for the handle.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
        // Closes it however this ends.
        let token = owned(token)?;
        let mut len = 0;
        // SAFETY: asks only for the length, so no buffer is needed.
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                std::ptr::null_mut(),
                0,
                &raw mut len,
            )
        };
        let mut user = vec![0_u64; (len as usize).div_ceil(8)];
        // SAFETY: `user` has `len` bytes, aligned for TOKEN_USER.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user.as_mut_ptr().cast(),
                len,
                &raw mut len,
            )
        })?;
        // SAFETY: filled in by the call above; the SID points into `user`.
        let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` is a valid SID.
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let acl_len = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + sid_len;
        let mut acl = vec![0_u64; acl_len.div_ceil(8)];
        let acl_ptr = acl.as_mut_ptr().cast::<ACL>();
        // SAFETY: `acl` has `acl_len` bytes, aligned. The SID is copied into it.
        check(unsafe { InitializeAcl(acl_ptr, acl_len as u32, ACL_REVISION) })?;
        check(unsafe { AddAccessAllowedAce(acl_ptr, ACL_REVISION, GENERIC_ALL, sid) })?;
        // SAFETY: an all-zero descriptor is what InitializeSecurityDescriptor expects.
        let mut descriptor: Box<SECURITY_DESCRIPTOR> = Box::new(unsafe { std::mem::zeroed() });
        let pointer = (&raw mut *descriptor).cast();
        // SAFETY: `descriptor` is valid, and `acl` lives as long as it does: both are in
        // the result, and the heap memory of each does not move.
        check(unsafe { InitializeSecurityDescriptor(pointer, SECURITY_DESCRIPTOR_REVISION) })?;
        check(unsafe { SetSecurityDescriptorDacl(pointer, 1, acl_ptr, 0) })?;
        Ok(Self {
            descriptor,
            _acl: acl,
        })
    }

    fn descriptor(&self) -> *mut std::ffi::c_void {
        (&raw const *self.descriptor).cast_mut().cast()
    }
}

enum Reply {
    Done,
    Lost,
    OtherVersion,
}

/// Pipes have no read timeout. So the first answer is awaited on a thread, which is
/// left behind if the instance does not answer: this process ends soon anyway.
fn hand_over(mut pipe: File, message: Vec<u8>, wait: bool) -> io::Result<Reply> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("otworz-hand-over".to_owned())
        .spawn(move || {
            let reply = pipe.write_all(&message).and_then(|()| {
                let mut reply = [0];
                pipe.read_exact(&mut reply)?;
                Ok(reply[0])
            });
            let _ = tx.send(reply.map(|reply| (reply, pipe)));
        })?;
    let (reply, mut pipe) = match rx.recv_timeout(PATIENCE) {
        Ok(reply) => reply?,
        Err(_) => return Err(io::ErrorKind::TimedOut.into()),
    };
    match reply {
        // The files are open from here on, so nothing may lead to opening them again.
        OPENED if wait && !wait_until_closed(&mut pipe) => Ok(Reply::Lost),
        OPENED => Ok(Reply::Done),
        OTHER_VERSION => Ok(Reply::OtherVersion),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Returns `false` if the instance ended without closing the tabs.
fn wait_until_closed(pipe: &mut File) -> bool {
    let mut reply = [0];
    loop {
        match pipe.read(&mut reply) {
            Ok(n) => return n == 1 && reply[0] == CLOSED,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

impl Instance {
    /// Starts answering invocations on a background thread, as on Unix.
    pub fn serve(
        self,
        deliver: impl Fn(OpenCommand, Box<dyn FnOnce() -> Option<Waiter> + Send>) -> bool
        + Send
        + 'static,
    ) -> io::Result<()> {
        let serve = move || {
            let Self {
                mut pipe,
                name,
                security,
                lock,
            } = self;
            loop {
                let connected = wait_for_invocation(&pipe);
                // Later invocations find the pipe busy until the next instance exists,
                // and try again.
                let Ok(next) = create_pipe(&name, &security, false) else {
                    break;
                };
                let pipe = std::mem::replace(&mut pipe, next);
                // A failed connection concerns only the invocation that made it.
                let Some((command, stream)) = connected.ok().and_then(|()| receive(pipe)) else {
                    continue;
                };
                let wait = command.wait;
                if !deliver(command, Box::new(move || opened(stream, wait))) {
                    break;
                }
            }
            // Stop listening before another process may take the place.
            drop(pipe);
            drop(lock);
        };
        thread::Builder::new()
            .name("otworz-instance".to_owned())
            .spawn(serve)?;
        Ok(())
    }
}

#[allow(unsafe_code)]
fn wait_for_invocation(pipe: &File) -> io::Result<()> {
    // SAFETY: the handle is a pipe instance this process created, used without
    // overlapped I/O.
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // It connected between creating the pipe and this call.
    if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) {
        return Ok(());
    }
    Err(e)
}

/// Reads the message. An invocation sends it as soon as it has connected.
fn receive(mut stream: File) -> Option<(OpenCommand, File)> {
    match message::read(&mut stream).ok()? {
        Received::Open(command) => Some((command, stream)),
        Received::OtherVersion => {
            let _ = stream.write_all(&[OTHER_VERSION]);
            None
        }
    }
}

fn opened(mut stream: File, wait: bool) -> Option<Waiter> {
    // If the invocation is gone, the files are open all the same.
    stream.write_all(&[OPENED]).ok()?;
    wait.then(|| Waiter {
        stream,
        finished: AtomicBool::new(false),
    })
}

/// An invocation that waits until its tabs are closed. The tabs share it, and dropping
/// it ends the wait.
#[derive(Debug)]
pub struct Waiter {
    stream: File,
    finished: AtomicBool,
}

impl Waiter {
    pub fn finish(&self) {
        if !self.finished.swap(true, Relaxed) {
            let _ = (&self.stream).write_all(&[CLOSED]);
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::mpsc::{Receiver, channel};

    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("oz-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn command(file: &str, wait: bool) -> OpenCommand {
        OpenCommand {
            cwd: r"C:\".into(),
            files: vec![file.into()],
            new_window: false,
            wait,
        }
    }

    fn no_start() -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Connects once the instance has made its next pipe instance. Until then, the only
    /// one is taken by the connection before, and connecting fails at once. `claim`
    /// tries again for that reason too.
    #[allow(unsafe_code)]
    fn connect_when_free(dir: &Path) -> File {
        loop {
            match connect(dir) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    let name = std::fs::read_to_string(dir.join(NAME)).unwrap();
                    let name = wide(name.as_ref());
                    let patience = PATIENCE.as_millis() as u32;
                    // SAFETY: `name` ends with a NUL and outlives the call.
                    let free = unsafe { WaitNamedPipeW(name.as_ptr(), patience) };
                    assert_ne!(free, 0, "{}", io::Error::last_os_error());
                }
                connected => return connected.unwrap(),
            }
        }
    }

    type Opened = Box<dyn FnOnce() -> Option<Waiter> + Send>;

    fn start(dir: &Dir) -> Receiver<(OpenCommand, Opened)> {
        let Role::Instance(instance) = claim(&dir.0, &command("first", false), no_start) else {
            panic!("not the instance");
        };
        let (tx, rx) = channel();
        instance
            .serve(move |command, opened| tx.send((command, opened)).is_ok())
            .unwrap();
        rx
    }

    // covers: FR-OPEN-7
    #[test]
    fn simultaneous_launches_make_one_instance_with_all_files() {
        const N: usize = 50;
        let dir = Dir::new("race");
        let barrier = Barrier::new(N);
        let (tx, rx) = channel();
        let instances = thread::scope(|scope| {
            let launch = |i: usize| {
                let (dir, barrier, tx) = (&dir, &barrier, tx.clone());
                scope.spawn(move || {
                    let mine = command(&i.to_string(), false);
                    barrier.wait();
                    match claim(&dir.0, &mine, no_start) {
                        Role::Instance(instance) => {
                            tx.send(mine).unwrap();
                            let deliver = move |command, opened: Opened| {
                                let sent = tx.send(command).is_ok();
                                opened();
                                sent
                            };
                            instance.serve(deliver).unwrap();
                            1
                        }
                        Role::HandedOver => 0,
                        role => panic!("{role:?}"),
                    }
                })
            };
            let launches: Vec<_> = (0..N).map(launch).collect();
            launches.into_iter().map(|l| l.join().unwrap()).sum::<i32>()
        });
        assert_eq!(instances, 1);
        let mut files: Vec<usize> = (0..N)
            .map(|_| {
                rx.recv().unwrap().files[0]
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        files.sort_unstable();
        assert_eq!(files, (0..N).collect::<Vec<_>>());
    }

    // covers: FR-OPEN-7
    #[test]
    fn waiting_lasts_until_the_tab_is_closed() {
        let dir = Dir::new("wait");
        let commands = start(&dir);
        let (done, is_done) = channel();
        thread::scope(|scope| {
            let dir = &dir;
            scope.spawn(move || {
                let role = claim(&dir.0, &command("a", true), no_start);
                assert!(matches!(role, Role::HandedOver));
                done.send(()).unwrap();
            });
            let (received, opened) = commands.recv().unwrap();
            assert_eq!(received, command("a", true));
            let waiter = opened().unwrap();
            assert!(is_done.try_recv().is_err());
            drop(waiter);
            is_done.recv().unwrap();
        });
    }

    #[test]
    fn a_stale_name_is_replaced() {
        let dir = Dir::new("stale");
        std::fs::write(dir.0.join(NAME), random_name()).unwrap();
        let role = claim(&dir.0, &command("a", false), no_start);
        assert!(matches!(role, Role::Instance(_)), "{role:?}");
        assert!(
            instance_only(&dir.0).unwrap().is_none(),
            "one instance only"
        );
    }

    #[test]
    fn nonsense_does_not_stop_the_instance() {
        let dir = Dir::new("noise");
        let commands = start(&dir);
        let mut noise = connect_when_free(&dir.0);
        noise.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        drop(noise);
        let mut newer = connect_when_free(&dir.0);
        newer.write_all(b"OTWZ\xff\xff").unwrap();
        let mut reply = [0];
        newer.read_exact(&mut reply).unwrap();
        assert_eq!(reply, [OTHER_VERSION]);
        thread::scope(|scope| {
            scope.spawn(|| claim(&dir.0, &command("a", false), no_start));
            let (received, opened) = commands.recv().unwrap();
            assert_eq!(received.files, ["a"]);
            assert!(opened().is_none());
        });
    }
}

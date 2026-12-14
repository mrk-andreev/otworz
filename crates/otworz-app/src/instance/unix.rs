//! The per-user endpoint on macOS and Linux: a socket and a lock file in a directory
//! that only the user can enter.
//!
//! The lock decides who the instance is. The kernel releases it however the process
//! ends, so a socket left behind by a crash is recognized and replaced.

use std::fs::{DirBuilder, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use super::message::{self, CLOSED, OPENED, OTHER_VERSION, Received};
use super::{OpenCommand, Role};

const SOCKET: &str = "instance.sock";
const LOCK: &str = "instance.lock";

/// How long to try before showing a window anyway.
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(10);
/// An invocation sends its message at once; do not let a stuck one block the others.
const READ_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub struct Instance {
    listener: UnixListener,
    /// Held until the process ends.
    lock: File,
}

/// The directory for the socket, created if needed. Fails if other users could have
/// made it or could use it, for example in a shared `/tmp`.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| cfg!(not(target_os = "macos")) && dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    private_dir(&base)
}

fn private_dir(base: &Path) -> io::Result<PathBuf> {
    let user = rustix::process::geteuid().as_raw();
    let dir = base.join(format!("otworz-{user}"));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != user || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not private to this user", dir.display()),
        ));
    }
    Ok(dir)
}

/// Hands `command` to the running instance, or makes this process the instance.
///
/// An invocation with `--wait` must end when its tabs close, which the instance itself
/// cannot do while it serves others. So if no instance runs, it calls `start_instance`
/// once, to start one in another process, and hands its files to that. Only if that
/// fails does it become the instance.
pub fn claim(
    dir: &Path,
    command: &OpenCommand,
    mut start_instance: impl FnMut() -> io::Result<()>,
) -> Role {
    let message = match message::encode(command) {
        Ok(message) => message,
        Err(e) => return Role::Alone(e.to_string()),
    };
    let socket = dir.join(SOCKET);
    let start = Instant::now();
    let mut started = !command.wait;
    loop {
        let problem = match UnixStream::connect(&socket) {
            Ok(stream) => match hand_over(stream, &message, command.wait) {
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
                    // It listens soon.
                    Ok(()) => io::ErrorKind::WouldBlock.into(),
                    Err(e) => {
                        eprintln!("otworz: --wait lasts until otworz quits: {e}");
                        continue;
                    }
                }
            }
            Err(_) => match listen(dir, &socket) {
                Ok(Some(instance)) => return Role::Instance(instance),
                // Another process is starting and will listen soon.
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
    listen(dir, &dir.join(SOCKET))
}

/// `None` if another process holds the lock.
fn listen(dir: &Path, socket: &Path) -> io::Result<Option<Instance>> {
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
    // Whoever made this socket is gone, because this process has the lock.
    match std::fs::remove_file(socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    Ok(Some(Instance { listener, lock }))
}

enum Reply {
    Done,
    Lost,
    OtherVersion,
}

fn hand_over(mut stream: UnixStream, message: &[u8], wait: bool) -> io::Result<Reply> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(message)?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    match reply[0] {
        // The files are open from here on, so nothing may lead to opening them again.
        OPENED if wait && !wait_until_closed(&mut stream) => Ok(Reply::Lost),
        OPENED => Ok(Reply::Done),
        OTHER_VERSION => Ok(Reply::OtherVersion),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Returns `false` if the instance ended without closing the tabs.
fn wait_until_closed(stream: &mut UnixStream) -> bool {
    let mut reply = [0];
    loop {
        match stream.read(&mut reply) {
            Ok(n) => return n == 1 && reply[0] == CLOSED,
            // The read timeout stays on: macOS refuses to change it once the other side
            // has closed the connection.
            Err(e) => match e.kind() {
                io::ErrorKind::WouldBlock
                | io::ErrorKind::TimedOut
                | io::ErrorKind::Interrupted => {}
                _ => return false,
            },
        }
    }
}

impl Instance {
    /// Starts answering invocations on a background thread. `deliver` gets each command
    /// and a function to call once its tabs exist; it returns `false` if the
    /// application is quitting.
    pub fn serve(
        self,
        deliver: impl Fn(OpenCommand, Box<dyn FnOnce() -> Option<Waiter> + Send>) -> bool
        + Send
        + 'static,
    ) -> io::Result<()> {
        let serve = move || {
            let Self { listener, lock } = self;
            for stream in listener.incoming() {
                // A failed connection concerns only the invocation that made it.
                let Some((command, stream)) = stream.ok().and_then(receive) else {
                    continue;
                };
                let wait = command.wait;
                if !deliver(command, Box::new(move || opened(stream, wait))) {
                    break;
                }
            }
            // Stop listening before another process may take the place.
            drop(listener);
            drop(lock);
        };
        thread::Builder::new()
            .name("otworz-instance".to_owned())
            .spawn(serve)?;
        Ok(())
    }
}

fn receive(mut stream: UnixStream) -> Option<(OpenCommand, UnixStream)> {
    stream.set_read_timeout(Some(READ_LIMIT)).ok()?;
    let received = message::read(&mut stream);
    // Replies are single bytes that always fit the buffer, and they are sent from the
    // UI thread, which must never block.
    stream.set_nonblocking(true).ok()?;
    match received.ok()? {
        Received::Open(command) => Some((command, stream)),
        Received::OtherVersion => {
            let _ = stream.write_all(&[OTHER_VERSION]);
            None
        }
    }
}

fn opened(mut stream: UnixStream, wait: bool) -> Option<Waiter> {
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
    stream: UnixStream,
    finished: AtomicBool,
}

impl Waiter {
    /// A waiter, and a function that tells whether its wait has ended.
    #[cfg(test)]
    pub fn for_test() -> (Self, impl FnMut() -> bool) {
        let (stream, mut invocation) = UnixStream::pair().unwrap();
        invocation.set_nonblocking(true).unwrap();
        let waiter = opened(stream, true).unwrap();
        invocation.read_exact(&mut [0]).unwrap(); // OPENED
        (waiter, move || {
            invocation.read(&mut [0]).is_ok_and(|n| n == 1)
        })
    }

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
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Barrier;
    use std::sync::mpsc::{self, Receiver, channel};

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            // Short, because socket paths are limited to about 100 bytes.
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
            cwd: "/".into(),
            files: vec![file.into()],
            new_window: false,
            wait,
        }
    }

    type Opened = Box<dyn FnOnce() -> Option<Waiter> + Send>;

    /// For invocations that find an instance, or that must become it.
    fn no_start() -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    // covers: FR-OPEN-7
    #[test]
    fn a_waiting_first_invocation_starts_an_instance_and_ends_with_its_tab() {
        let dir = Dir::new("first");
        let (tx, commands) = channel::<(OpenCommand, Opened)>();
        let (done, is_done) = mpsc::channel();
        let mut starts = 0;
        thread::scope(|scope| {
            let dir = &dir;
            scope.spawn(move || {
                // Another process in the application; a thread here.
                let start = || {
                    starts += 1;
                    let Some(instance) = instance_only(&dir.0)? else {
                        panic!("the place is free");
                    };
                    let tx = tx.clone();
                    instance.serve(move |command, opened| tx.send((command, opened)).is_ok())
                };
                let role = claim(&dir.0, &command("a", true), start);
                assert!(matches!(role, Role::HandedOver), "{role:?}");
                assert_eq!(starts, 1);
                done.send(()).unwrap();
            });
            let (received, opened) = commands.recv().unwrap();
            assert_eq!(received, command("a", true));
            let waiter = opened().unwrap();
            assert!(is_done.try_recv().is_err(), "the tab is still open");
            drop(waiter);
            is_done.recv().unwrap();
        });
        // The instance goes on serving others.
        thread::scope(|scope| {
            scope.spawn(|| claim(&dir.0, &command("b", false), no_start));
            let (received, opened) = commands.recv().unwrap();
            assert_eq!(received.files, ["b"]);
            assert!(opened().is_none());
        });
    }

    // covers: FR-OPEN-7
    #[test]
    fn a_waiting_invocation_that_cannot_start_an_instance_becomes_one() {
        let dir = Dir::new("nostart");
        let role = claim(&dir.0, &command("a", true), no_start);
        assert!(matches!(role, Role::Instance(_)), "{role:?}");
        assert!(
            instance_only(&dir.0).unwrap().is_none(),
            "one instance only"
        );
    }

    fn start(dir: &Dir) -> Receiver<(OpenCommand, Opened)> {
        let Role::Instance(instance) = claim(&dir.0, &command("first", false), no_start) else {
            panic!("not the instance");
        };
        let (tx, rx) = channel();
        let deliver = move |command, opened| tx.send((command, opened)).is_ok();
        instance.serve(deliver).unwrap();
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
    fn waiting_lasts_until_the_last_tab_is_closed() {
        let dir = Dir::new("wait");
        let commands = start(&dir);
        let (done, is_done) = mpsc::channel();
        thread::scope(|scope| {
            let dir = &dir;
            scope.spawn(move || {
                let role = claim(&dir.0, &command("a", true), no_start);
                assert!(matches!(role, Role::HandedOver));
                done.send(()).unwrap();
            });
            let (received, opened) = commands.recv().unwrap();
            assert_eq!(received, command("a", true));
            let first = std::sync::Arc::new(opened().unwrap());
            let second = first.clone();
            drop(first);
            assert!(is_done.try_recv().is_err());
            drop(second);
            is_done.recv().unwrap();
        });
    }

    #[test]
    fn closing_at_once_still_counts_as_opened() {
        let dir = Dir::new("fast");
        let commands = start(&dir);
        for _ in 0..200 {
            thread::scope(|scope| {
                let waiting = scope.spawn(|| claim(&dir.0, &command("a", true), no_start));
                let (_, opened) = commands.recv().unwrap();
                drop(opened());
                assert!(matches!(waiting.join().unwrap(), Role::HandedOver));
            });
        }
    }

    #[test]
    fn a_waiting_invocation_notices_a_crash() {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs); // closed without a word
        assert!(!wait_until_closed(&mut ours));
    }

    #[test]
    fn a_quitting_instance_is_replaced() {
        let dir = Dir::new("quit");
        // The application is gone, but its thread still accepts one connection.
        drop(start(&dir));
        assert!(matches!(
            claim(&dir.0, &command("a", false), no_start),
            Role::Instance(_)
        ));
    }

    #[test]
    fn nonsense_does_not_stop_the_instance() {
        let dir = Dir::new("noise");
        let commands = start(&dir);
        let mut noise = UnixStream::connect(dir.0.join(SOCKET)).unwrap();
        noise.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        drop(UnixStream::connect(dir.0.join(SOCKET)).unwrap());
        let mut newer = UnixStream::connect(dir.0.join(SOCKET)).unwrap();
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

    #[test]
    fn a_directory_that_others_can_enter_is_refused() {
        let base = Dir::new("private");
        let dir = private_dir(&base.0).unwrap();
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(private_dir(&base.0).unwrap(), dir, "used again");
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
        let err = private_dir(&base.0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&base.0, &dir).unwrap();
        assert!(private_dir(&base.0).is_err(), "a link is not the directory");
    }

    /// Not a test by itself: the process that the next test kills.
    #[test]
    fn helper_process() {
        let Some(dir) = std::env::var_os("OTWORZ_TEST_INSTANCE_DIR") else {
            return;
        };
        let Role::Instance(_instance) = claim(Path::new(&dir), &command("x", false), no_start)
        else {
            panic!("not the instance");
        };
        println!("ready");
        // Until the parent kills this process, or ends itself.
        let _ = io::stdin().read(&mut [0]);
    }

    #[test]
    fn a_killed_instance_is_replaced() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let dir = Dir::new("kill");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "instance::unix::tests::helper_process",
                "--nocapture",
            ])
            .env("OTWORZ_TEST_INSTANCE_DIR", &dir.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = io::BufReader::new(child.stdout.take().unwrap());
        assert!(output.lines().any(|line| line.unwrap().ends_with("ready")));
        child.kill().unwrap(); // SIGKILL: no cleanup of any kind
        child.wait().unwrap();
        assert!(dir.0.join(SOCKET).exists(), "left behind");
        let role = claim(&dir.0, &command("a", false), no_start);
        assert!(matches!(role, Role::Instance(_)), "{role:?}");
    }
}

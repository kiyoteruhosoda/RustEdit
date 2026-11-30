//! One running copy per user. A second launch hands its files to the copy
//! already running and ends, so they open as tabs there instead of in a new
//! process; a launch with no files gets a new window in that copy.
//!
//! The hand-off is one line of JSON over a named pipe on Windows and a Unix
//! socket elsewhere, answered with one line: `ok` when the running copy took
//! it, anything else when it is on its way out (the new launch then waits and
//! starts on its own). The shell only sees the [`Receiver`] that [`Listener`]
//! fills, so its tests feed requests through a plain channel.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Files a launch was given. Empty means "a new window with a blank tab".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenRequest {
    pub paths: Vec<PathBuf>,
}

impl OpenRequest {
    /// From command-line arguments, made absolute: the running copy has its
    /// own working folder.
    pub fn from_args(args: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            paths: args
                .into_iter()
                .map(|p| std::path::absolute(&p).unwrap_or(p))
                .collect(),
        }
    }
}

/// What [`claim`] found.
pub enum Claim {
    /// No copy was running: this one is it, and serves later launches.
    First(Listener),
    /// A running copy took the request: this launch has nothing left to do.
    Handed,
}

/// How long a launch keeps trying while a running copy is closing.
const PATIENCE: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_millis(50);

/// The name the running copy answers to: per app and per user.
pub fn name_for(app: &str) -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let user: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{app}-{user}")
}

/// Hand `request` to the running copy, or become the running copy.
pub fn claim(name: &str, request: &OpenRequest) -> std::io::Result<Claim> {
    claim_within(name, request, PATIENCE)
}

fn claim_within(name: &str, request: &OpenRequest, patience: Duration) -> std::io::Result<Claim> {
    let line = encode(request)?;
    let deadline = Instant::now() + patience;
    loop {
        match sys::try_claim(name, &line)? {
            Some(claim) => return Ok(claim),
            None if Instant::now() < deadline => std::thread::sleep(RETRY),
            None => {
                return Err(std::io::Error::other(
                    "the running copy did not take the files in time",
                ));
            }
        }
    }
}

fn encode(request: &OpenRequest) -> std::io::Result<String> {
    // Lossy rather than refused: a name Windows can store but UTF-8 cannot is
    // rare enough that opening the nearest thing beats opening nothing.
    let paths: Vec<String> = request
        .paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let mut line = serde_json::to_string(&paths).map_err(std::io::Error::other)?;
    line.push('\n');
    Ok(line)
}

fn decode(line: &str) -> Option<OpenRequest> {
    let paths: Vec<String> = serde_json::from_str(line.trim()).ok()?;
    Some(OpenRequest {
        paths: paths.into_iter().map(PathBuf::from).collect(),
    })
}

/// Send one request on a connected stream and read the answer.
/// `Ok(true)`: taken. `Ok(false)`: the running copy is closing.
fn send<S: std::io::Read + Write>(mut stream: S, line: &str) -> std::io::Result<bool> {
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    Ok(answer.trim() == "ok")
}

/// Read one request from a connected stream, pass it on, answer.
fn serve_one<S: std::io::Read + Write>(
    stream: S,
    tx: &Sender<OpenRequest>,
    wake: &dyn Fn(),
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let taken = match decode(&line) {
        // Fails once the app has let go of the receiver: it is closing.
        Some(request) => tx.send(request).is_ok(),
        None => false,
    };
    if taken {
        wake();
    }
    let stream = reader.get_mut();
    stream.write_all(if taken { b"ok\n" } else { b"no\n" })?;
    stream.flush()
}

/// The running copy's end. Serves until the process ends.
pub struct Listener {
    inner: sys::Listener,
}

impl Listener {
    /// Start serving on a thread. `wake` is called after each request is
    /// queued, to get the window to look at the receiver.
    pub fn serve(self, wake: impl Fn() + Send + 'static) -> Receiver<OpenRequest> {
        let (tx, rx) = channel();
        let inner = self.inner;
        std::thread::spawn(move || inner.run(&tx, &wake));
        rx
    }
}

#[cfg(unix)]
mod sys {
    use std::io::ErrorKind;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::mpsc::Sender;
    use std::time::Duration;

    use super::{Claim, OpenRequest};

    pub struct Listener {
        listener: UnixListener,
    }

    fn socket_path(name: &str) -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        dir.join(format!("{name}.sock"))
    }

    /// `Ok(None)`: try again shortly.
    pub fn try_claim(name: &str, line: &str) -> std::io::Result<Option<Claim>> {
        let path = socket_path(name);
        match UnixStream::connect(&path) {
            Ok(stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                Ok(super::send(stream, line)?.then_some(Claim::Handed))
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                if e.kind() == ErrorKind::ConnectionRefused {
                    // Left by a copy that did not end normally.
                    let _ = std::fs::remove_file(&path);
                }
                match UnixListener::bind(&path) {
                    Ok(listener) => Ok(Some(Claim::First(super::Listener {
                        inner: Listener { listener },
                    }))),
                    // Another launch got there first: hand to it next time.
                    Err(e) if e.kind() == ErrorKind::AddrInUse => Ok(None),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    impl Listener {
        pub fn run(self, tx: &Sender<OpenRequest>, wake: &dyn Fn()) {
            for stream in self.listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = super::serve_one(stream, tx, wake);
            }
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io::ErrorKind;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::mpsc::Sender;

    use super::{Claim, OpenRequest};

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    /// Byte stream, blocking, local clients only.
    const PIPE_MODE: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    /// Lets whichever process takes the request bring its window to the front.
    const ASFW_ANY: u32 = u32::MAX;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer: u32,
            in_buffer: u32,
            default_timeout: u32,
            security: *const c_void,
        ) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, overlapped: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
    }

    pub struct Listener {
        name: Vec<u16>,
        first: File,
    }

    fn pipe_path(name: &str) -> String {
        format!(r"\\.\pipe\{name}")
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn create(name: &[u16], first: bool) -> std::io::Result<File> {
        let flags = PIPE_ACCESS_DUPLEX
            | if first {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        // SAFETY: `name` is NUL-terminated and outlives the call; no security
        // attributes (the default: only this user and administrators may
        // write to it).
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                flags,
                PIPE_MODE,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: a fresh handle nothing else owns; the File closes it.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// `Ok(None)`: try again shortly.
    pub fn try_claim(name: &str, line: &str) -> std::io::Result<Option<Claim>> {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_path(name))
        {
            Ok(pipe) => {
                // SAFETY: no pointers; failure only means the window may
                // flash in the taskbar instead of coming to the front.
                unsafe {
                    AllowSetForegroundWindow(ASFW_ANY);
                }
                Ok(super::send(pipe, line)?.then_some(Claim::Handed))
            }
            // Between two instances of the pipe: the running copy is about
            // to make the next one.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => Ok(None),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let wide_name = wide(&pipe_path(name));
                match create(&wide_name, true) {
                    Ok(first) => Ok(Some(Claim::First(super::Listener {
                        inner: Listener {
                            name: wide_name,
                            first,
                        },
                    }))),
                    // Another launch made it first.
                    Err(_) => Ok(None),
                }
            }
            Err(e) => Err(e),
        }
    }

    impl Listener {
        pub fn run(self, tx: &Sender<OpenRequest>, wake: &dyn Fn()) {
            let mut current = self.first;
            loop {
                // SAFETY: a valid pipe handle owned by `current`; blocking
                // mode, so no OVERLAPPED.
                let connected =
                    unsafe { ConnectNamedPipe(current.as_raw_handle(), std::ptr::null_mut()) != 0 }
                        || std::io::Error::last_os_error().raw_os_error()
                            == Some(ERROR_PIPE_CONNECTED);
                // The next instance exists before this one goes, so the name
                // never lapses and a launch never mistakes the gap for "not
                // running".
                let next = create(&self.name, false);
                if connected {
                    let _ = super::serve_one(&current, tx, wake);
                    // Waits until the other end has read the answer.
                    let _ = current.sync_all();
                }
                match next {
                    Ok(next) => current = next,
                    Err(_) => return,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_name() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        format!("desk-shell-test-{}-{nanos}", std::process::id())
    }

    #[test]
    fn a_second_launch_hands_its_files_to_the_first() {
        let name = unique_name();
        let first = match claim(&name, &OpenRequest::default()).unwrap() {
            Claim::First(listener) => listener,
            Claim::Handed => panic!("nothing was running yet"),
        };
        let (woke_tx, woke_rx) = channel();
        let rx = first.serve(move || {
            let _ = woke_tx.send(());
        });

        let request = OpenRequest {
            paths: vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/日本語.log"),
            ],
        };
        assert!(matches!(claim(&name, &request).unwrap(), Claim::Handed));
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got, request);
        woke_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // No files: still handed over, as a request for a blank tab.
        assert!(matches!(
            claim(&name, &OpenRequest::default()).unwrap(),
            Claim::Handed
        ));
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(got.paths.is_empty());
    }

    #[test]
    fn a_closing_copy_does_not_swallow_the_files() {
        let name = unique_name();
        let first = match claim(&name, &OpenRequest::default()).unwrap() {
            Claim::First(listener) => listener,
            Claim::Handed => panic!("nothing was running yet"),
        };
        let rx = first.serve(|| {});
        // The app lets go of the receiver as it closes.
        drop(rx);
        let request = OpenRequest {
            paths: vec![PathBuf::from("/tmp/a.txt")],
        };
        // Not "handed": the launch keeps trying, then gives up.
        assert!(claim_within(&name, &request, Duration::from_millis(300)).is_err());
    }

    #[test]
    fn relative_paths_are_made_absolute_for_the_running_copy() {
        let request = OpenRequest::from_args([PathBuf::from("notes.txt")]);
        assert!(request.paths[0].is_absolute());
        assert!(request.paths[0].ends_with("notes.txt"));
    }

    #[test]
    fn the_name_is_safe_for_a_pipe() {
        let name = name_for("RustEdit");
        assert!(name.starts_with("RustEdit-"));
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
    }
}

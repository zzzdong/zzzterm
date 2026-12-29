//! Local shell support: spawns a local shell under a real PTY and bridges its
//! stdin/stdout to the VT emulator.
//!
//! Communication is synchronous and channel-based so the UI thread (which never
//! `.await`s and has no Tokio runtime) can send input directly while a background
//! thread pumps process output back into the VT.
//!
//! Windows uses `conpty` (`CreatePseudoConsole` with flags = 0). `portable-pty` is
//! deliberately not used there: it passes `PSEUDOCONSOLE_WIN32_INPUT_MODE`, which
//! makes the shell ignore written VT input (symptom: only ~4 bytes of init output,
//! then a blank screen with a blinking cursor). Unix uses `portable-pty`'s native PTY.
//!
//! VT replies (`Event::PtyWrite`, such as the response to `ESC[6n` cursor position
//! requests) are written back through a shared writer so interactive shells never
//! block waiting for a terminal response.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

use rune::Waker;

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;
type SharedWaker = Arc<Mutex<Option<Waker>>>;

#[cfg(windows)]
type ProcessHandle = conpty::Process;
#[cfg(unix)]
type ProcessHandle = Box<dyn portable_pty::Child + Send>;

/// A running local shell process bridged to the terminal through a real PTY.
pub struct LocalShell {
    /// Shared PTY input (keyboard input and VT replies).
    writer: SharedWriter,
    /// Shared UI waker so `attach_waker` can update restored local shell tabs.
    waker: SharedWaker,
    /// Receiver for process output bytes (fed into the VT).
    output_rx: Receiver<Vec<u8>>,
    /// Keeps the pseudo console / child process alive; dropping it terminates the shell.
    _process: ProcessHandle,
    /// Master PTY handle used for resize on Unix.
    #[cfg(unix)]
    _master: Box<dyn portable_pty::MasterPty + Send>,
    /// Join handle for the output reader thread.
    _reader_thread: Option<thread::JoinHandle<()>>,
}

impl LocalShell {
    /// Spawns a local shell under a PTY.
    ///
    /// If `shell_cmd` is `Some`, that command is used; otherwise the platform
    /// default shell is resolved (`pwsh`/`powershell`/`cmd` on Windows, `$SHELL` on Unix).
    /// `waker`, when present, is called whenever the reader thread receives output so
    /// the UI repaints even while idle.
    pub fn spawn(
        cols: u16,
        rows: u16,
        shell_cmd: Option<&str>,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let shell = match shell_cmd {
            Some(cmd) if !cmd.trim().is_empty() => cmd.trim().to_string(),
            _ => Self::default_shell(),
        };
        let (reader, writer, process) = spawn_platform(&shell, cols, rows)?;
        // Bounded channel provides backpressure to the PTY when the UI stalls.
        let (output_tx, output_rx) = mpsc::sync_channel(512);
        let waker_slot = Arc::new(Mutex::new(waker));
        let thread_waker = Arc::clone(&waker_slot);

        let reader_thread = thread::Builder::new()
            .name("zzzterm-local-shell-read".to_string())
            .spawn(move || {
                let mut reader = reader;
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if output_tx.send(buf[..n].to_vec()).is_ok() {
                                let w = thread_waker
                                    .lock()
                                    .ok()
                                    .and_then(|slot| slot.as_ref().cloned());
                                if let Some(w) = w {
                                    w();
                                }
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn reader thread: {e}"))?;

        Ok(Self {
            writer,
            waker: waker_slot,
            output_rx,
            _process: process,
            #[cfg(unix)]
            _master: master,
            _reader_thread: Some(reader_thread),
        })
    }

    /// Installs or replaces the UI waker (used when a restored tab is attached to Rune).
    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    /// Returns a callback that feeds VT emulator replies (DSR/DA/OSC) back to the PTY.
    pub fn reply_handler(&self) -> Arc<dyn Fn(String) + Send + Sync> {
        let writer = Arc::clone(&self.writer);
        Arc::new(move |reply| {
            if let Ok(mut w) = writer.lock() {
                let _ = w.write_all(reply.as_bytes());
                let _ = w.flush();
            }
        })
    }

    /// Discovers available local shells on the current platform.
    ///
    /// Returns a list of `(label, command)` pairs suitable for a settings dropdown.
    /// On Windows this includes `pwsh.exe`, `powershell.exe`, and `cmd.exe`;
    /// on Unix it includes `$SHELL` and common fallbacks.
    pub fn discover_shells() -> Vec<(String, String)> {
        let mut shells = Vec::new();
        if cfg!(windows) {
            // Prefer modern PowerShell, then legacy PowerShell, then cmd.
            for name in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
                if let Some(path) = which(name) {
                    let label = match name {
                        "pwsh.exe" => "PowerShell (Core)",
                        "powershell.exe" => "Windows PowerShell",
                        "cmd.exe" => "Command Prompt",
                        _ => name,
                    };
                    shells.push((label.to_string(), path.to_string_lossy().into_owned()));
                }
            }
        } else {
            if let Ok(shell) = std::env::var("SHELL")
                && !shell.is_empty()
            {
                shells.push((
                    format!("Shell ({})", shell.split('/').next_back().unwrap_or(&shell)),
                    shell,
                ));
            }
            for name in ["bash", "zsh", "sh"] {
                if let Some(path) = which(name) {
                    let label = match name {
                        "bash" => "Bash",
                        "zsh" => "Zsh",
                        "sh" => "POSIX sh",
                        _ => name,
                    };
                    if !shells
                        .iter()
                        .any(|(_, c)| c == &path.to_string_lossy().into_owned())
                    {
                        shells.push((label.to_string(), path.to_string_lossy().into_owned()));
                    }
                }
            }
        }
        shells
    }

    /// Sends input bytes to the shell process PTY (non-blocking, sync-safe).
    pub fn send_input(&self, bytes: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// Drains available output from the shell process.
    pub fn drain_output(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Ok(bytes) = self.output_rx.try_recv() {
            if bytes.is_empty() {
                continue;
            }
            out.push(bytes);
        }
        out
    }

    /// Returns true if the shell process is still running.
    #[cfg(windows)]
    pub fn is_running(&self) -> bool {
        self._process.is_alive()
    }

    /// Returns true if the shell process is still running.
    #[cfg(unix)]
    pub fn is_running(&self) -> bool {
        self._process
            .try_wait()
            .map(|s| s.is_none())
            .unwrap_or(false)
    }

    /// Resizes the PTY to the given dimensions.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        #[cfg(windows)]
        {
            let cols = i16::try_from(cols).unwrap_or(i16::MAX);
            let rows = i16::try_from(rows).unwrap_or(i16::MAX);
            let _ = self._process.resize(cols, rows);
        }
        #[cfg(unix)]
        {
            let _ = self._master.resize(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    /// Resolves the default shell for the current platform.
    fn default_shell() -> String {
        if cfg!(windows) {
            ["pwsh.exe", "powershell.exe"]
                .into_iter()
                .find_map(which)
                .or_else(|| which("cmd.exe"))
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "cmd.exe".to_owned())
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_owned())
        }
    }
}

#[cfg(windows)]
fn spawn_platform(
    shell: &str,
    cols: u16,
    rows: u16,
) -> Result<(Box<dyn Read + Send>, SharedWriter, ProcessHandle), String> {
    let mut command = std::process::Command::new(shell);
    command.env("TERM", "xterm-256color");
    if let Ok(cwd) = std::env::current_dir() {
        command.current_dir(cwd);
    }
    let mut options = conpty::ProcessOptions::default();
    options.set_console_size(Some((
        i16::try_from(cols).unwrap_or(i16::MAX),
        i16::try_from(rows).unwrap_or(i16::MAX),
    )));
    let mut process = options
        .spawn(command)
        .map_err(|e| format!("spawn {shell}: {e}"))?;
    // `PipeReader` is not `Send` in older conpty releases; transfer the handle to
    // `std::fs::File` for the background reader thread.
    let reader: std::fs::File = process
        .output()
        .map_err(|e| format!("pty output: {e}"))?
        .into();
    let writer = process.input().map_err(|e| format!("pty input: {e}"))?;
    Ok((
        Box::new(reader),
        Arc::new(Mutex::new(Box::new(writer))),
        process,
    ))
}

#[cfg(unix)]
fn spawn_platform(
    shell: &str,
    cols: u16,
    rows: u16,
) -> Result<
    (
        Box<dyn Read + Send>,
        SharedWriter,
        ProcessHandle,
        Box<dyn portable_pty::MasterPty + Send>,
    ),
    String,
> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("openpty: {e}"))?;
    let mut command = CommandBuilder::new(shell);
    command.env("TERM", "xterm-256color");
    if let Ok(cwd) = std::env::current_dir() {
        command.cwd(cwd);
    }
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("spawn {shell}: {e}"))?;
    // Closing the slave on Unix lets the master reader observe EOF when the child exits.
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("try_clone_reader: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("take_writer: {e}"))?;
    Ok((reader, Arc::new(Mutex::new(writer)), child, pair.master))
}

fn is_explicit_path(name: &str) -> bool {
    name.contains('/') || name.contains('\\') || (name.len() >= 2 && name.as_bytes()[1] == b':')
}

fn which_in(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if is_explicit_path(name) {
        let direct = PathBuf::from(name);
        return direct.is_file().then_some(direct);
    }
    let path = path?;
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn which(name: &str) -> Option<PathBuf> {
    // Bare executable names must only be resolved through PATH, never the current
    // working directory (prevents a planted `pwsh.exe` in a project folder from running).
    which_in(name, std::env::var_os("PATH").as_deref())
}

impl Drop for LocalShell {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = self._process.exit(0);
        }
        #[cfg(unix)]
        {
            let _ = self._process.kill();
            let _ = self._process.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_shell_module_compiles() {
        let _ = std::process::id();
    }

    #[test]
    fn default_shell_resolves_to_an_executable() {
        let shell = LocalShell::default_shell();
        assert!(!shell.is_empty());
        assert!(
            PathBuf::from(&shell).is_file(),
            "默认 shell 应是可执行文件: {shell}"
        );
    }

    #[test]
    fn local_shell_prints_prompt_and_runs_command() {
        let shell = LocalShell::spawn(80, 24, None, None).expect("spawn local shell");
        assert!(shell.is_running());

        let mut output = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            output.extend(shell.drain_output());
            if output
                .iter()
                .any(|chunk| String::from_utf8_lossy(chunk).contains('\u{1b}'))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!output.is_empty(), "本地 shell 应输出初始化内容或提示符");

        shell.send_input(b"echo zzzterm-local-ok\r");
        let mut text: Vec<u8> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            for chunk in shell.drain_output() {
                text.extend_from_slice(&chunk);
            }
            let joined = String::from_utf8_lossy(&text);
            if joined.contains("zzzterm-local-ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let joined = String::from_utf8_lossy(&text);
        assert!(
            joined.contains("zzzterm-local-ok"),
            "本地 shell 应回显并执行命令，实际输出: {joined:?}"
        );
    }

    #[test]
    fn which_only_resolves_bare_names_from_path_not_cwd() {
        assert!(!is_explicit_path("bash"));
        assert!(!is_explicit_path("pwsh.exe"));
        assert!(is_explicit_path("/bin/sh"));
        assert!(is_explicit_path("C:\\Windows\\cmd.exe"));
        assert!(is_explicit_path("dir/tool"));

        let dir = std::env::temp_dir().join(format!(
            "zzzterm-which-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("zzzterm-fake-shell");
        std::fs::write(&exe, b"x").unwrap();
        let path_var = std::ffi::OsString::from(dir.to_string_lossy().into_owned());
        assert_eq!(
            which_in("zzzterm-fake-shell", Some(&path_var)),
            Some(exe.clone())
        );
        assert_eq!(
            which_in(&exe.to_string_lossy(), Some(std::ffi::OsStr::new(""))),
            Some(exe)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn powershell_runs_under_conpty() {
        let Some((_, powershell)) = LocalShell::discover_shells()
            .into_iter()
            .find(|(label, _)| label == "PowerShell (Core)")
        else {
            return;
        };
        let shell = LocalShell::spawn(80, 24, Some(&powershell), None).expect("spawn powershell");
        shell.send_input(b"Write-Output 'zzzterm-pwsh-ok'\r");
        let mut text: Vec<u8> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            for chunk in shell.drain_output() {
                text.extend_from_slice(&chunk);
            }
            let joined = String::from_utf8_lossy(&text);
            if joined.contains("zzzterm-pwsh-ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let joined = String::from_utf8_lossy(&text);
        assert!(
            joined.contains("zzzterm-pwsh-ok"),
            "PowerShell (Core) 应回显并执行命令，实际输出: {joined:?}"
        );
    }
}

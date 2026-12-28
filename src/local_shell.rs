//! Local shell support: spawns a local shell process (powershell/cmd on Windows,
//! bash/zsh on Unix) and bridges its stdin/stdout to the VT emulator.
//!
//! Communication is channel-based so the UI thread (which never `.await`s) can
//! send input via a sync `UnboundedSender`, while background Tokio tasks pump
//! process output back into the VT.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// A running local shell process bridged to the terminal.
pub struct LocalShell {
    /// The child process handle (kept alive so it isn't dropped).
    _child: Option<Child>,
    /// Sender for bytes to write to the child process stdin.
    input_tx: UnboundedSender<Vec<u8>>,
    /// Receiver for process output bytes (fed into the VT).
    output_rx: UnboundedReceiver<Vec<u8>>,
}

impl LocalShell {
    /// Spawns the default local shell for the current platform.
    pub fn spawn(cols: u16, rows: u16) -> Result<Self, String> {
        let (_cols, _rows) = (cols, rows); // reserved for future PTY resize
        let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
        let (output_tx, output_rx) = tokio::sync::mpsc::unbounded_channel();

        #[cfg(windows)]
        {
            Self::spawn_windows(input_tx, input_rx, output_tx, output_rx)
        }
        #[cfg(unix)]
        {
            Self::spawn_unix(input_tx, input_rx, output_tx, output_rx)
        }
    }

    /// Sends input bytes to the shell process stdin (non-blocking, sync-safe).
    pub fn send_input(&self, bytes: &[u8]) {
        let _ = self.input_tx.send(bytes.to_vec());
    }

    /// Drains available output from the shell process.
    pub fn drain_output(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Ok(bytes) = self.output_rx.try_recv() {
            out.push(bytes);
        }
        out
    }

    /// Returns true if the shell process is still running.
    pub fn is_running(&mut self) -> bool {
        match &mut self._child {
            Some(child) => child.try_wait().map(|s| s.is_none()).unwrap_or(false),
            None => false,
        }
    }

    #[cfg(windows)]
    fn spawn_windows(
        input_tx: UnboundedSender<Vec<u8>>,
        input_rx: UnboundedReceiver<Vec<u8>>,
        output_tx: UnboundedSender<Vec<u8>>,
        output_rx: UnboundedReceiver<Vec<u8>>,
    ) -> Result<Self, String> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let shell = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut cmd = Command::new(&shell);
        // A GUI-subsystem process spawning cmd.exe/powershell otherwise gets a
        // visible console window; keep the shell purely inside our VT grid.
        cmd.creation_flags(CREATE_NO_WINDOW);
        if shell.contains("powershell") || shell.contains("pwsh") {
            cmd.arg("-NoExit")
                .arg("-Command")
                .arg("$Host.UI.RawUI.WindowTitle='zzzterm local shell'");
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| format!("spawn {shell}: {e}"))?;
        let stdin = child.stdin.take().ok_or("failed to take stdin")?;
        let stdout = child.stdout.take().ok_or("failed to take stdout")?;
        let stderr = child.stderr.take().ok_or("failed to take stderr")?;

        // Stdin writer task: read from input_rx, write to child stdin.
        let _stdin_writer = tokio::spawn(async move {
            let mut stdin = stdin;
            let mut input_rx = input_rx;
            while let Some(bytes) = input_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        });

        // Stdout pump.
        let tx = output_tx.clone();
        tokio::spawn(async move {
            let _ = Self::pump_stream(stdout, tx).await;
        });
        // Stderr pump.
        let tx2 = output_tx;
        tokio::spawn(async move {
            let _ = Self::pump_stream(stderr, tx2).await;
        });

        Ok(Self {
            _child: Some(child),
            input_tx,
            output_rx,
        })
    }

    #[cfg(unix)]
    fn spawn_unix(
        input_tx: UnboundedSender<Vec<u8>>,
        input_rx: UnboundedReceiver<Vec<u8>>,
        output_tx: UnboundedSender<Vec<u8>>,
        output_rx: UnboundedReceiver<Vec<u8>>,
    ) -> Result<Self, String> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".to_string());
        let mut cmd = Command::new(&shell);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| format!("spawn {shell}: {e}"))?;
        let stdin = child.stdin.take().ok_or("failed to take stdin")?;
        let stdout = child.stdout.take().ok_or("failed to take stdout")?;
        let stderr = child.stderr.take().ok_or("failed to take stderr")?;

        let _stdin_writer = tokio::spawn(async move {
            let mut stdin = stdin;
            let mut input_rx = input_rx;
            while let Some(bytes) = input_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        });

        let tx = output_tx.clone();
        tokio::spawn(async move {
            let _ = Self::pump_stream(stdout, tx).await;
        });
        let tx2 = output_tx;
        tokio::spawn(async move {
            let _ = Self::pump_stream(stderr, tx2).await;
        });

        Ok(Self {
            _child: Some(child),
            input_tx,
            output_rx,
        })
    }

    async fn pump_stream<S>(mut stream: S, tx: UnboundedSender<Vec<u8>>)
    where
        S: AsyncReadExt + Unpin,
    {
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let _ = tx.send(buf[..n].to_vec());
                }
                Err(_) => break,
            }
        }
    }
}

impl Drop for LocalShell {
    fn drop(&mut self) {
        if let Some(child) = &mut self._child {
            let _ = child.start_kill();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_shell_module_compiles() {
        // Just verify the module compiles. Spawning a real shell requires a Tokio
        // runtime and is tested manually instead.
        let _ = std::process::id();
    }
}

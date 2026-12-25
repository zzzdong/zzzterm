//! ZMODEM sans-I/O integration on top of `zmodem2` (Transport layer; never imports Rune).
//!
//! - `scan_zmodem` / `holdback_len`: pure-memory frame signature sniffer for `ZRQINIT`/`ZRINIT`
//!   (ZHEX / ZBIN / ZBIN32, single or double `ZPAD`), safe across chunk boundaries.
//! - `spawn_zmodem_engine`: runs a `zmodem2` state machine on Tokio without blocking the shell
//!   channel. Wire input arrives via a channel fed from shell output; wire output is returned
//!   to the session loop for writing; unconsumed post-session bytes are returned via `Finished`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use zmodem2::{Action, Event, FileInfo, Position, Receiver, Sender};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZmInitKind {
    /// Remote `sz` sender asks to initiate -> local is Receiver (download).
    ZrqInit,
    /// Remote `rz` receiver announces readiness -> local is Sender (upload).
    ZrInit,
}

const PATTERNS: [(&[u8], ZmInitKind); 12] = [
    (b"**\x18B00", ZmInitKind::ZrqInit),
    (b"**\x18B01", ZmInitKind::ZrInit),
    (b"*\x18B00", ZmInitKind::ZrqInit),
    (b"*\x18B01", ZmInitKind::ZrInit),
    (b"**\x18A\x00", ZmInitKind::ZrqInit),
    (b"**\x18A\x01", ZmInitKind::ZrInit),
    (b"*\x18A\x00", ZmInitKind::ZrqInit),
    (b"*\x18A\x01", ZmInitKind::ZrInit),
    (b"**\x18C\x00", ZmInitKind::ZrqInit),
    (b"**\x18C\x01", ZmInitKind::ZrInit),
    (b"*\x18C\x00", ZmInitKind::ZrqInit),
    (b"*\x18C\x01", ZmInitKind::ZrInit),
];

/// Finds the earliest ZMODEM init header (`ZRQINIT` or `ZRINIT`) in `input`.
pub fn scan_zmodem(input: &[u8]) -> Option<(usize, ZmInitKind)> {
    let mut best: Option<(usize, ZmInitKind)> = None;
    for (pat, kind) in PATTERNS {
        if pat.len() > input.len() {
            continue;
        }
        for i in 0..=input.len() - pat.len() {
            if &input[i..i + pat.len()] == pat {
                if best.is_none_or(|(bpos, _)| i < bpos) {
                    best = Some((i, kind));
                }
                break;
            }
        }
    }
    best
}

/// Length of the longest suffix of `input` that is a proper prefix of any signature pattern.
/// Normal terminal text almost never holds back more than 0–1 bytes, so VT latency is negligible.
pub fn holdback_len(input: &[u8]) -> usize {
    let max_pat = PATTERNS.iter().map(|(p, _)| p.len()).max().unwrap_or(1);
    let limit = input.len().min(max_pat - 1);
    for len in (1..=limit).rev() {
        let suffix = &input[input.len() - len..];
        if PATTERNS
            .iter()
            .any(|(p, _)| p.len() > len && &p[..len] == suffix)
        {
            return len;
        }
    }
    0
}

#[derive(Clone, Debug)]
pub enum ZmTransportEvent {
    /// Sniffer matched an init frame and engine started.
    Detected {
        kind: ZmInitKind,
    },
    FileStarted {
        is_upload: bool,
        name: String,
        total: u64,
    },
    Progress {
        name: String,
        transferred: u64,
        total: u64,
        bps: f64,
    },
    FileCompleted {
        name: String,
        saved_to: Option<PathBuf>,
    },
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug)]
pub enum ZmCtrl {
    Cancel,
}

#[derive(Debug)]
pub enum ZmEngineMsg {
    WireOut(Vec<u8>),
    Event(ZmTransportEvent),
    Finished { leftover: Vec<u8> },
}

#[derive(Clone, Debug)]
pub enum ZmEngineMode {
    /// Remote `sz` -> receive file(s) into `download_dir`.
    Receive,
    /// Local upload to remote receiver (`rz`). `Some(path)` starts sending immediately on creation.
    Send(PathBuf),
}

pub struct ZmLink {
    pub input_tx: UnboundedSender<Vec<u8>>,
    pub ctrl_tx: UnboundedSender<ZmCtrl>,
    pub engine_rx: UnboundedReceiver<ZmEngineMsg>,
}

/// Must be called from within a Tokio runtime.
pub fn spawn_zmodem_engine(
    mode: ZmEngineMode,
    init_kind: ZmInitKind,
    initial_wire: Vec<u8>,
    download_dir: PathBuf,
) -> ZmLink {
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();
    let (engine_tx, engine_rx) = tokio::sync::mpsc::unbounded_channel();

    tokio::spawn(async move {
        run_engine(
            mode,
            init_kind,
            initial_wire,
            download_dir,
            input_rx,
            ctrl_rx,
            engine_tx,
        )
        .await;
    });

    ZmLink {
        input_tx,
        ctrl_tx,
        engine_rx,
    }
}

enum Driver {
    Rx(Box<Receiver>),
    Tx(Box<Sender>),
}

enum OwnedAction {
    WriteWire(Vec<u8>),
    ReadFile { offset: u64, max_len: usize },
    WriteFile(Vec<u8>),
    Event(OwnedEvent),
    Idle,
}

enum OwnedEvent {
    FileStarted { name: String, size: Option<u64> },
    FileCompleted,
    SessionCompleted,
    Aborted,
}

impl Driver {
    fn poll_owned(&mut self) -> OwnedAction {
        match self {
            Driver::Rx(rx) => match rx.poll() {
                Action::WriteWire(b) => OwnedAction::WriteWire(b.to_vec()),
                Action::WriteFile(b) => OwnedAction::WriteFile(b.to_vec()),
                Action::Event(e) => OwnedAction::Event(own_event(e)),
                Action::Idle => OwnedAction::Idle,
                _ => OwnedAction::Idle,
            },
            Driver::Tx(tx) => match tx.poll() {
                Action::WriteWire(b) => OwnedAction::WriteWire(b.to_vec()),
                Action::ReadFile { offset, max_len } => OwnedAction::ReadFile {
                    offset: u64::from(offset.get()),
                    max_len,
                },
                Action::Event(e) => OwnedAction::Event(own_event(e)),
                Action::Idle => OwnedAction::Idle,
                _ => OwnedAction::Idle,
            },
        }
    }

    fn wire_written(&mut self, n: usize) {
        match self {
            Driver::Rx(rx) => rx.wire_written(n),
            Driver::Tx(tx) => tx.wire_written(n),
        }
    }

    fn submit_wire(&mut self, input: &[u8]) -> Result<usize, String> {
        match self {
            Driver::Rx(rx) => rx.submit_wire(input).map_err(|e| e.to_string()),
            Driver::Tx(tx) => tx.submit_wire(input).map_err(|e| e.to_string()),
        }
    }

    fn file_written(&mut self, n: usize) -> Result<(), String> {
        match self {
            Driver::Rx(rx) => rx.file_written(n).map_err(|e| e.to_string()),
            Driver::Tx(_) => Ok(()),
        }
    }

    fn submit_file(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Driver::Tx(tx) => tx.submit_file(data).map_err(|e| e.to_string()),
            Driver::Rx(_) => Ok(()),
        }
    }

    fn timeout(&mut self) -> Result<(), String> {
        match self {
            Driver::Rx(rx) => rx.timeout().map_err(|e| e.to_string()),
            Driver::Tx(tx) => tx.timeout().map_err(|e| e.to_string()),
        }
    }

    fn abort(&mut self) {
        match self {
            Driver::Rx(rx) => {
                let _ = rx.abort();
            }
            Driver::Tx(tx) => tx.abort(),
        }
    }
}

fn own_event(e: Event<'_>) -> OwnedEvent {
    match e {
        Event::FileStarted(info) => OwnedEvent::FileStarted {
            name: String::from_utf8_lossy(info.name).into_owned(),
            size: info.size.map(|p| u64::from(p.get())),
        },
        Event::FileCompleted => OwnedEvent::FileCompleted,
        Event::SessionCompleted => OwnedEvent::SessionCompleted,
        Event::Aborted => OwnedEvent::Aborted,
        _ => OwnedEvent::SessionCompleted,
    }
}

fn sanitize_file_name(raw: &str) -> String {
    Path::new(raw)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .unwrap_or_else(|| "zmodem-download.bin".to_string())
}

#[allow(clippy::too_many_arguments)]
async fn run_engine(
    mode: ZmEngineMode,
    init_kind: ZmInitKind,
    initial_wire: Vec<u8>,
    download_dir: PathBuf,
    mut input_rx: UnboundedReceiver<Vec<u8>>,
    mut ctrl_rx: UnboundedReceiver<ZmCtrl>,
    engine_tx: UnboundedSender<ZmEngineMsg>,
) {
    let send_event = |ev: ZmTransportEvent| {
        let _ = engine_tx.send(ZmEngineMsg::Event(ev));
    };
    send_event(ZmTransportEvent::Detected { kind: init_kind });

    let mut send_source: Option<tokio::fs::File> = None;
    let mut init_name = String::new();
    let mut init_total = 0u64;

    let mut driver = match &mode {
        ZmEngineMode::Receive => match Receiver::new() {
            Ok(mut rx) => {
                rx.set_manual_file_accept(false);
                Driver::Rx(Box::new(rx))
            }
            Err(e) => {
                send_event(ZmTransportEvent::Failed(format!("init receiver: {e}")));
                let _ = engine_tx.send(ZmEngineMsg::Finished {
                    leftover: initial_wire,
                });
                return;
            }
        },
        ZmEngineMode::Send(path) => {
            let meta = match tokio::fs::metadata(path).await {
                Ok(m) => m,
                Err(e) => {
                    send_event(ZmTransportEvent::Failed(format!(
                        "stat {}: {e}",
                        path.display()
                    )));
                    let _ = engine_tx.send(ZmEngineMsg::Finished {
                        leftover: initial_wire,
                    });
                    return;
                }
            };
            if meta.len() > u64::from(u32::MAX) {
                send_event(ZmTransportEvent::Failed(
                    "ZMODEM 仅支持小于 4GB 的文件".into(),
                ));
                let _ = engine_tx.send(ZmEngineMsg::Finished {
                    leftover: initial_wire,
                });
                return;
            }
            let mut tx = match Sender::new() {
                Ok(t) => t,
                Err(e) => {
                    send_event(ZmTransportEvent::Failed(format!("init sender: {e}")));
                    let _ = engine_tx.send(ZmEngineMsg::Finished {
                        leftover: initial_wire,
                    });
                    return;
                }
            };
            let file_name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload.bin".to_string());
            let info = FileInfo::new(file_name.as_bytes(), Some(Position::new(meta.len() as u32)));
            if let Err(e) = tx.start_file(info).and_then(|()| tx.finish()) {
                send_event(ZmTransportEvent::Failed(format!("queue file offer: {e}")));
                let _ = engine_tx.send(ZmEngineMsg::Finished {
                    leftover: initial_wire,
                });
                return;
            }
            init_total = meta.len();
            init_name = file_name.clone();
            match tokio::fs::File::open(path).await {
                Ok(f) => send_source = Some(f),
                Err(e) => {
                    send_event(ZmTransportEvent::Failed(format!(
                        "open {}: {e}",
                        path.display()
                    )));
                    let _ = engine_tx.send(ZmEngineMsg::Finished {
                        leftover: initial_wire,
                    });
                    return;
                }
            }
            Driver::Tx(Box::new(tx))
        }
    };

    let mut in_buf: Vec<u8> = initial_wire;
    let mut out_wire: Vec<u8> = Vec::new();
    let mut rx_file: Option<tokio::fs::File> = None;
    let mut rx_path: Option<PathBuf> = None;
    let mut cur_name = init_name;
    let mut cur_total = init_total;
    let mut cur_done = 0u64;
    let mut last_emit = Instant::now();
    let mut anchor_time = Instant::now();
    let mut anchor_bytes = 0u64;
    let mut idle_ticks = 0u32;
    // GNU lrzsz `sz` on PTYs exits after receiving our ZFIN reply without sending the final
    // `OO` over-and-out bytes. Track our ZFIN reply after at least one completed file and
    // bound the wait so the shell prompt is restored promptly and never swallowed.
    let mut rx_files_done = 0usize;
    let mut zfin_reply_at: Option<Instant> = None;
    let mut post_tail: Vec<u8> = Vec::new();

    if let ZmEngineMode::Send(_) = &mode {
        send_event(ZmTransportEvent::FileStarted {
            is_upload: true,
            name: cur_name.clone(),
            total: cur_total,
        });
    }

    let mut session_completed = false;
    let mut session_aborted = false;
    let mut fatal_err: Option<String> = None;

    macro_rules! emit_progress {
        ($force:expr) => {
            if $force || last_emit.elapsed() >= Duration::from_millis(60) {
                let elapsed = anchor_time.elapsed().as_secs_f64().max(1e-3);
                let bps = (cur_done.saturating_sub(anchor_bytes)) as f64 / elapsed;
                send_event(ZmTransportEvent::Progress {
                    name: cur_name.clone(),
                    transferred: cur_done,
                    total: cur_total,
                    bps,
                });
                last_emit = Instant::now();
                anchor_time = last_emit;
                anchor_bytes = cur_done;
            }
        };
    }

    macro_rules! flush_wire {
        () => {
            if !out_wire.is_empty() {
                let bytes = std::mem::take(&mut out_wire);
                let _ = engine_tx.send(ZmEngineMsg::WireOut(bytes));
            }
        };
    }

    loop {
        // Drain state-machine work until Idle.
        loop {
            let action = driver.poll_owned();
            match action {
                OwnedAction::WriteWire(b) => {
                    if !mode_is_send(&mode)
                        && rx_files_done > 0
                        && contains_zfin_header(&b)
                        && zfin_reply_at.is_none()
                    {
                        zfin_reply_at = Some(Instant::now());
                    }
                    let n = b.len();
                    out_wire.extend_from_slice(&b);
                    driver.wire_written(n);
                }
                OwnedAction::ReadFile { offset, max_len } => {
                    let mut data = vec![0u8; max_len];
                    let res: Result<usize, String> = async {
                        let f = send_source
                            .as_mut()
                            .ok_or_else(|| "source file not open".to_string())?;
                        f.seek(std::io::SeekFrom::Start(offset))
                            .await
                            .map_err(|e| e.to_string())?;
                        f.read(&mut data).await.map_err(|e| e.to_string())
                    }
                    .await;
                    match res {
                        Ok(n) => {
                            data.truncate(n);
                            if let Err(e) = driver.submit_file(&data) {
                                fatal_err = Some(e);
                                break;
                            }
                            cur_done = cur_done.max(offset + n as u64);
                            idle_ticks = 0;
                            emit_progress!(cur_total > 0 && cur_done >= cur_total);
                        }
                        Err(e) => {
                            fatal_err = Some(e);
                            break;
                        }
                    }
                }
                OwnedAction::WriteFile(b) => {
                    let res: Result<(), String> = async {
                        let f = rx_file
                            .as_mut()
                            .ok_or_else(|| "destination file not open".to_string())?;
                        f.write_all(&b).await.map_err(|e| e.to_string())
                    }
                    .await;
                    match res {
                        Ok(()) => {
                            if let Err(e) = driver.file_written(b.len()) {
                                fatal_err = Some(e);
                                break;
                            }
                            cur_done += b.len() as u64;
                            idle_ticks = 0;
                            emit_progress!(cur_total > 0 && cur_done >= cur_total);
                        }
                        Err(e) => {
                            fatal_err = Some(e);
                            break;
                        }
                    }
                }
                OwnedAction::Event(ev) => match ev {
                    OwnedEvent::FileStarted { name, size } => {
                        let clean = sanitize_file_name(&name);
                        cur_name = clean.clone();
                        cur_total = size.unwrap_or(0);
                        cur_done = 0;
                        anchor_time = Instant::now();
                        anchor_bytes = 0;
                        last_emit = Instant::now();
                        let dest = download_dir.join(&clean);
                        if let Some(parent) = dest.parent() {
                            let _ = tokio::fs::create_dir_all(parent).await;
                        }
                        match tokio::fs::File::create(&dest).await {
                            Ok(f) => {
                                rx_file = Some(f);
                                rx_path = Some(dest);
                                send_event(ZmTransportEvent::FileStarted {
                                    is_upload: false,
                                    name: cur_name.clone(),
                                    total: cur_total,
                                });
                            }
                            Err(e) => {
                                fatal_err = Some(format!("create {}: {e}", dest.display()));
                                break;
                            }
                        }
                    }
                    OwnedEvent::FileCompleted => {
                        if !mode_is_send(&mode) {
                            rx_files_done += 1;
                        }
                        zfin_reply_at = None;
                        let saved = rx_path.take();
                        if let Some(mut f) = rx_file.take()
                            && let Err(e) = f.flush().await
                        {
                            fatal_err = Some(format!("flush received file: {e}"));
                            break;
                        }
                        if mode_is_send(&mode) {
                            cur_done = cur_total;
                        }
                        emit_progress!(true);
                        send_event(ZmTransportEvent::FileCompleted {
                            name: cur_name.clone(),
                            saved_to: saved,
                        });
                    }
                    OwnedEvent::SessionCompleted => session_completed = true,
                    OwnedEvent::Aborted => session_aborted = true,
                },
                OwnedAction::Idle => break,
            }
            flush_wire!();
        }

        flush_wire!();

        if session_completed || session_aborted || fatal_err.is_some() {
            break;
        }

        if let Some(since) = zfin_reply_at {
            if since.elapsed() >= Duration::from_millis(800) {
                // Peer finished after ZFIN exchange without `OO` (lrzsz PTY quirk).
                session_completed = true;
                break;
            }
            // Only feed 'O' bytes (which `zmodem2` scans for in WaitOverAndOut); keep all
            // other bytes (shell prompt, lrzsz summary) for the VT via `Finished`.
            let mut o_only = Vec::new();
            for &byte in &in_buf {
                if byte == b'O' {
                    o_only.push(byte);
                } else {
                    post_tail.push(byte);
                }
            }
            in_buf.clear();
            if !post_tail.is_empty() {
                post_tail = strip_zfin_frames(&post_tail);
            }
            if !o_only.is_empty() {
                let _ = driver.submit_wire(&o_only);
                continue;
            }
        }

        // Feed buffered wire input to the sans-I/O machine.
        if !in_buf.is_empty() {
            match driver.submit_wire(&in_buf) {
                Ok(consumed) if consumed > 0 => {
                    in_buf.drain(..consumed);
                    idle_ticks = 0;
                    continue;
                }
                Ok(_) => {}
                Err(e) => {
                    fatal_err = Some(e);
                    break;
                }
            }
        }

        // Idle: wait for more shell bytes, cancel command, or protocol timeout tick.
        tokio::select! {
            msg = input_rx.recv() => {
                match msg {
                    Some(bytes) => {
                        in_buf.extend_from_slice(&bytes);
                        idle_ticks = 0;
                    }
                    None => {
                        driver.abort();
                        break;
                    }
                }
            }
            cmd = ctrl_rx.recv() => {
                match cmd {
                    Some(ZmCtrl::Cancel) | None => {
                        driver.abort();
                        // Drain abort cancel sequence before leaving loop.
                        for _ in 0..32 {
                            match driver.poll_owned() {
                                OwnedAction::WriteWire(b) => {
                                    let n = b.len();
                                    out_wire.extend_from_slice(&b);
                                    driver.wire_written(n);
                                }
                                OwnedAction::Idle => break,
                                _ => {}
                            }
                        }
                        flush_wire!();
                        break;
                    }
                }
            }
            _ = tokio::time::sleep(if zfin_reply_at.is_some() { Duration::from_millis(100) } else { Duration::from_secs(2) }) => {
                if zfin_reply_at.is_some() {
                    // Grace period after our ZFIN reply: do not retransmit ZFIN into the shell.
                    continue;
                }
                idle_ticks += 1;
                let _ = driver.timeout();
                if idle_ticks > 15 {
                    fatal_err = Some("ZMODEM 对端超过 30 秒无响应".to_string());
                    driver.abort();
                    break;
                }
            }
        }
    }

    // Drain any final wire bytes produced by abort/timeout before reporting Finished.
    for _ in 0..32 {
        match driver.poll_owned() {
            OwnedAction::WriteWire(b) => {
                let n = b.len();
                out_wire.extend_from_slice(&b);
                driver.wire_written(n);
            }
            _ => break,
        }
    }
    flush_wire!();

    if session_completed {
        send_event(ZmTransportEvent::Completed);
    } else if let Some(err) = fatal_err {
        send_event(ZmTransportEvent::Failed(err));
    } else {
        send_event(ZmTransportEvent::Cancelled);
    }

    // Clean up partial file on unfinished receive.
    if !session_completed && let Some(path) = rx_path.take() {
        let _ = tokio::fs::remove_file(path).await;
    }

    // Gather unconsumed / post-session shell bytes so run_session can feed them back to VT.
    let mut leftover = post_tail;
    leftover.extend_from_slice(&in_buf);
    while let Ok(extra) = input_rx.try_recv() {
        leftover.extend_from_slice(&extra);
    }
    let _ = engine_tx.send(ZmEngineMsg::Finished { leftover });
}

fn mode_is_send(mode: &ZmEngineMode) -> bool {
    matches!(mode, ZmEngineMode::Send(_))
}

fn contains_zfin_header(bytes: &[u8]) -> bool {
    // ZHEX (`B08`) and binary (`\x18A\x08` / `\x18C\x08`) ZFIN frame type markers.
    [
        b"\x18B08".as_slice(),
        b"\x18A\x08".as_slice(),
        b"\x18C\x08".as_slice(),
    ]
    .iter()
    .any(|p| bytes.windows(p.len()).any(|w| w == *p))
}

/// Drops stray retransmitted ZHEX ZFIN headers from bytes being returned to the VT.
fn strip_zfin_frames(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"**\x18B08") || rest.starts_with(b"*\x18B08") {
            // ZHEX ZFIN header is 20 bytes total: 4 prefix + 12 hex + \r\n (or \r\x8a).
            if rest.starts_with(b"**\x18B08") && rest.len() >= 20 {
                i += 20;
                continue;
            }
            if rest.starts_with(b"*\x18B08") && rest.len() >= 19 {
                i += 19;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffer_detects_zrqinit_and_zrinit_and_holdback() {
        let line = b"\r\nsome shell prompt ** \x18 text ";
        assert!(scan_zmodem(line).is_none());
        let mut data = line.to_vec();
        data.extend_from_slice(b"**\x18B00 01000023be50\r\n");
        let (pos, kind) = scan_zmodem(&data).unwrap();
        assert_eq!(pos, line.len());
        assert_eq!(kind, ZmInitKind::ZrqInit);

        // ZRINIT ZHEX and binary ZBIN.
        let zr = b"noise**\x18B01000323be50\r\n";
        assert_eq!(scan_zmodem(zr), Some((5, ZmInitKind::ZrInit)));
        let zbin = b"**\x18A\x01\x00\x00";
        assert_eq!(scan_zmodem(zbin), Some((0, ZmInitKind::ZrInit)));

        // Holdback across chunk split of "**\x18B00".
        let first = b"prompt**\x18B";
        let hb = holdback_len(first);
        assert_eq!(hb, 4);
        let rest = &first[..first.len() - hb];
        let mut next = first[first.len() - hb..].to_vec();
        next.extend_from_slice(b"00...");
        let (p, k) = scan_zmodem(&next).unwrap();
        assert_eq!(p, 0);
        assert_eq!(k, ZmInitKind::ZrqInit);
        let mut combined = rest.to_vec();
        combined.extend_from_slice(&next);
        assert_eq!(&combined[6..], b"**\x18B00...");
    }
}

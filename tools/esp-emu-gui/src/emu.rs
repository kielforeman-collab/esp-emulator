//! The emulator child process: spawn, restart, pause (audit M8).
//!
//! The GUI spawns the prebuilt `esp-emu` binary and talks to it
//! over cosim/control TCP; it does not touch the emulator core.
//! [`restart_emu`] is the Reset button / Apply & restart path,
//! with the spawn-first ordering from audit M10.

use crate::chrome::ConsoleLog;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Identity of the emulator child for pause signalling
/// (audit medium 20): a bare pid can be recycled by the OS
/// after the child dies, and SIGSTOP to a recycled pid stops
/// an unrelated process. The pid is therefore stored with
/// the process start time (`/proc/<pid>/stat` field 22) and
/// cmdline captured at spawn; `set_paused` re-reads both and
/// refuses to signal on any mismatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChildIdentity {
    pub(crate) pid: u32,
    start_time: u64,
    cmdline: Vec<u8>,
}

pub(crate) type EmuPid = Arc<Mutex<Option<ChildIdentity>>>;

fn capture_identity(pid: u32) -> Option<ChildIdentity> {
    if pid <= 1 || pid == std::process::id() {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens: fields after the last
    // ')' start at field 3 (state); starttime is field 22.
    let after = stat.rsplit_once(')')?.1;
    let start_time: u64 = after.split_whitespace().nth(19)?.parse().ok()?;
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if cmdline.is_empty() {
        return None;
    }
    Some(ChildIdentity {
        pid,
        start_time,
        cmdline,
    })
}

fn identity_verified(id: &ChildIdentity) -> bool {
    capture_identity(id.pid).as_ref() == Some(id)
}

/// Store the identity of `pid` (None clears). A pid whose
/// identity cannot be captured stores nothing: pause then
/// refuses rather than signalling unverified.
pub(crate) fn store_emu_pid(slot: &EmuPid, pid: Option<u32>) {
    // Capture may race the child's exec (cmdline reads empty
    // mid-exec); retry briefly before giving up.
    let mut id = pid.and_then(capture_identity);
    for _ in 0..50 {
        if id.is_some() || pid.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
        id = pid.and_then(capture_identity);
    }
    if let Ok(mut g) = slot.lock() {
        *g = id;
    }
}

#[cfg(test)]
pub(crate) fn emu_pid_value(slot: &EmuPid) -> u32 {
    slot.lock()
        .ok()
        .and_then(|g| g.as_ref().map(|id| id.pid))
        .unwrap_or(0)
}

pub(crate) fn new_emu_pid(child: Option<&Child>) -> EmuPid {
    let slot: EmuPid = Arc::new(Mutex::new(None));
    store_emu_pid(&slot, child.map(|c| c.id()));
    slot
}

/// Everything needed to (re)spawn the emulator child.
pub(crate) struct EmuConfig {
    pub(crate) esp_emu: String,
    pub(crate) chip: String,
    pub(crate) cosim_addr: String,
    pub(crate) control_addr: String,
    /// control-tcp auth token for the bridge child (audit
    /// blocker 4): passed via ESP_CONTROL_TOKEN env, never
    /// argv. None for the closed core, which has no auth.
    pub(crate) control_token: Option<String>,
    pub(crate) log_path: String,
    /// Core controls (GUI B v2): RV32 JIT, pacing, speed limit.
    pub(crate) jit: bool,
    pub(crate) pacing: bool,
    pub(crate) speed_limit: f32,
}

/// The running emulator child, shared with the event loop so the
/// Reset button / Pause can reach it. Reader threads (spawned in
/// `spawn_emu`) hold the pipes, not this struct.
pub(crate) struct EmuProc {
    /// None in launcher mode (no session launched yet) or
    /// after Stop.
    pub(crate) child: Option<Child>,
    // No pid field (audit L11): it was write-only. Pause/resume
    // signal through the `emu_pid` atomic, which restart_emu
    // updates; that atomic is the live pid.
}

/// One reader thread per child stream: every line goes to the log
/// file *and* the chrome console — the two agree line for line.
/// The thread exits on EOF (child killed / exited).
fn spawn_tee_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    console: Arc<ConsoleLog>,
    log_sink: Arc<Mutex<File>>,
) {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line) {
                Ok(0) => break, // EOF: child gone
                Ok(_) => {
                    let text = line.trim_end_matches(['\n', '\r']).to_string();
                    if let Ok(mut f) = log_sink.lock() {
                        let _ = writeln!(f, "{text}");
                        let _ = f.flush();
                    }
                    console.push(text);
                }
                Err(_) => break,
            }
        }
    });
}

/// Per-session control-tcp token: 16 bytes from /dev/urandom
/// as hex; time+pid fallback where urandom is unavailable.
pub(crate) fn generate_control_token() -> String {
    use std::io::Read;
    let mut buf = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let x = t ^ ((std::process::id() as u128) << 64);
        buf = x.to_le_bytes();
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Spawn the emulator with piped stdout/stderr. The caller owns
/// the returned `Child` (in `EmuProc`); the pipes are owned by
/// the tee-reader threads.
pub(crate) fn spawn_emu(
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> std::io::Result<Child> {
    log_info!(
        "gui: spawning {} --chip {} --firmware {} --cosim-tcp {} --control-tcp {} --net user{}",
        cfg.esp_emu,
        cfg.chip,
        firmware,
        cfg.cosim_addr,
        cfg.control_addr,
        if board.is_empty() {
            String::new()
        } else {
            format!(" --cosim-board {board}")
        }
    );
    let mut cmd = Command::new(&cfg.esp_emu);
    // Core controls: JIT via env, read by esp32sim's block
    // caches (RV32_JIT for P4, XTENSA_JIT for S3). Only the
    // bridge gets them; the closed core is left untouched.
    // Pacing/speed are bridge flags for the same reason.
    let is_bridge = cfg.esp_emu.contains("bridge");
    if is_bridge {
        cmd.env("RV32_JIT", if cfg.jit { "1" } else { "0" });
        cmd.env("XTENSA_JIT", if cfg.jit { "1" } else { "0" });
        if let Some(token) = &cfg.control_token {
            cmd.env("ESP_CONTROL_TOKEN", token);
        }
    }
    cmd.arg("--chip")
        .arg(&cfg.chip)
        .arg("--firmware")
        .arg(firmware)
        .arg("--cosim-tcp")
        .arg(&cfg.cosim_addr)
        .arg("--control-tcp")
        .arg(&cfg.control_addr)
        .arg("--net")
        .arg("user");
    if !board.is_empty() {
        cmd.arg("--cosim-board").arg(board);
    }
    if is_bridge {
        if !cfg.pacing {
            cmd.arg("--unpaced");
        } else {
            // Always explicit: pacing-on at 1.0 used to pass no
            // flag and fall into the bridge rt slow path.
            cmd.arg("--speed-limit").arg(format!("{}", cfg.speed_limit));
        }
    }
    // Linux: tie the child's lifetime to the GUI's. A GUI crash
    // (e.g. the lavapipe --secs exit segfault) otherwise orphans
    // the bridge, which keeps holding the cosim/control ports
    // and blocks the next session's bind. PR_SET_PDEATHSIG
    // delivers SIGTERM when the parent thread that spawned it
    // dies; the getppid re-check closes the race where the
    // parent already died before prctl ran. spawn_emu is only
    // called from the main/event thread, which lives as long
    // as the GUI.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: pre_exec runs in the forked child before exec;
        // prctl/getppid/_exit are async-signal-safe and no
        // allocation or locking happens here.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    libc::_exit(127);
                }
                Ok(())
            });
        }
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(out) = child.stdout.take() {
        spawn_tee_reader(out, console.clone(), log_sink.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_tee_reader(err, console.clone(), log_sink.clone());
    }
    Ok(child)
}

/// Spawn a replacement emulator and give it a short grace
/// period to prove it stays up. `Exited` is kept distinct from
/// a spawn error: a child that starts but dies immediately is
/// the expected shape of a port-bind failure while the old
/// child still holds the cosim/control ports, whereas a spawn
/// error (missing/non-executable binary) means no replacement
/// is possible at all and the old session must be left alone.
enum SpawnOutcome {
    Up(Child),
    Exited(String),
}

fn spawn_and_grace(
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> Result<SpawnOutcome, String> {
    let mut child = spawn_emu(cfg, firmware, board, console, log_sink)
        .map_err(|e| format!("spawn failed: {e}"))?;
    // ~300 ms: long enough for a startup bind/config failure to
    // surface, short enough that Reset still feels immediate.
    for _ in 0..12 {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(SpawnOutcome::Exited(status.to_string())),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot poll new emulator: {e}"));
            }
        }
    }
    Ok(SpawnOutcome::Up(child))
}

/// Full child-process restart (the Reset button / Apply & restart):
/// respawn with the given firmware/board, then retire the old
/// child. The cosim and control threads reconnect on their own
/// (same ports); the old tee readers exit on EOF. Validates the
/// paths first so a typo can never kill a running session. Also
/// stores the new pid in `emu_pid` — `set_paused` signals
/// through that atomic, and without this update Pause after a
/// Reset SIGSTOPs the dead original pid (Phase 4 bug 1).
///
/// Ordering (audit M10): the replacement is spawned *before*
/// the old child is killed and before the log is truncated, so
/// a spawn failure (bad `esp-emu` path, missing binary) leaves
/// the running session and its log untouched. The one wrinkle
/// is ports: the old child still holds the cosim/control
/// listeners, so a replacement that dies immediately is most
/// likely a bind failure — in that case the old child is
/// retired and the spawn retried once with the ports free.
/// The log is truncated only once a replacement is actually
/// up, so a failed restart keeps the old run's diagnostics.
/// (Startup lines the new child prints during the grace poll
/// land in the console but are truncated out of the log file;
/// everything after the swap is logged as before.)
pub(crate) fn restart_emu(
    emu: &Arc<Mutex<EmuProc>>,
    emu_pid: &EmuPid,
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> Result<(), String> {
    if !std::path::Path::new(firmware).exists() {
        return Err(format!("firmware {firmware} does not exist"));
    }
    if !board.is_empty() && !std::path::Path::new(board).exists() {
        return Err(format!("board {board} does not exist"));
    }
    let mut proc = emu.lock().map_err(|e| format!("emu lock: {e}"))?;
    // Spawn first: on a spawn error nothing has been touched.
    let child = match spawn_and_grace(cfg, firmware, board, console, log_sink)? {
        SpawnOutcome::Up(child) => child,
        SpawnOutcome::Exited(status) => {
            // Most likely the old child's ports. Retire it and
            // retry once; the log is still not truncated, so if
            // the retry also dies the old diagnostics survive.
            console.push(format!(
                "--- reset: replacement exited immediately ({status}); retiring old emulator and retrying ---"
            ));
            if let Some(old) = proc.child.as_mut() {
                let _ = old.kill();
                let _ = old.wait();
            }
            match spawn_and_grace(cfg, firmware, board, console, log_sink) {
                Ok(SpawnOutcome::Up(child)) => child,
                Ok(SpawnOutcome::Exited(status)) => {
                    store_emu_pid(emu_pid, None);
                    return Err(format!(
                        "new emulator exited immediately ({status}); log preserved at {}",
                        cfg.log_path
                    ));
                }
                Err(e) => {
                    store_emu_pid(emu_pid, None);
                    return Err(format!("{e}; log preserved at {}", cfg.log_path));
                }
            }
        }
    };
    // A replacement is up: truncate the log for the new run.
    // If even that fails, kill the replacement; the old child
    // (if it was not already retired for the retry) keeps its
    // session and log.
    let mut child = child;
    match File::create(&cfg.log_path) {
        Ok(f) => match log_sink.lock() {
            Ok(mut sink) => *sink = f,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("log lock: {e}"));
            }
        },
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("cannot create log {}: {e}", cfg.log_path));
        }
    }
    console.push("--- reset: emulator restarted ---".to_string());
    // Retire the old child (a no-op if the retry path already
    // did) and install the replacement.
    if let Some(old) = proc.child.as_mut() {
        let _ = old.kill();
        let _ = old.wait();
    }
    store_emu_pid(emu_pid, Some(child.id()));
    proc.child = Some(child);
    Ok(())
}

/// Stop the core (launcher Stop button): kill + reap, pid 0.
pub(crate) fn stop_emu(emu: &Arc<Mutex<EmuProc>>, emu_pid: &EmuPid) {
    if let Ok(mut proc) = emu.lock() {
        if let Some(mut child) = proc.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    store_emu_pid(emu_pid, None);
}

/// Poll whether the core died on its own. Returns the exit
/// status string once (child reaped, slot cleared).
pub(crate) fn poll_core_died(emu: &Arc<Mutex<EmuProc>>, emu_pid: &EmuPid) -> Option<String> {
    let mut proc = emu.lock().ok()?;
    let child = proc.child.as_mut()?;
    match child.try_wait() {
        Ok(Some(status)) => {
            proc.child = None;
            store_emu_pid(emu_pid, None);
            Some(status.to_string())
        }
        _ => None,
    }
}

/// SIGSTOP (pause) / SIGCONT (resume) the emulator child. The
/// core stops mid-tick; the cosim thread spins on its 500 ms read
/// timeout and the control thread holds input instead of
/// transacting against the stopped child (audit L9 — see
/// control.rs), and both resume cleanly — no reconnect storm,
/// no lost frames (the guest simply produces none while
/// stopped). Err carries the status-line message; the caller
/// keeps the paused flag truthful on failure.
pub(crate) fn set_paused(paused: bool, slot: &EmuPid) -> Result<String, String> {
    let id = slot
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .ok_or_else(|| "pause: no emulator running".to_string())?;
    // PID-reuse guard (audit medium 20): never signal a pid
    // whose start time/cmdline no longer match the child we
    // spawned.
    if !identity_verified(&id) {
        return Err(format!(
            "pause refused: pid {} identity changed (child exited or pid recycled)",
            id.pid
        ));
    }
    let pid = id.pid;
    let sig = if paused { libc::SIGSTOP } else { libc::SIGCONT };
    let rc = unsafe { libc::kill(pid as libc::pid_t, sig) };
    if rc == 0 {
        Ok(if paused {
            "paused (SIGSTOP)".to_string()
        } else {
            "resumed (SIGCONT)".to_string()
        })
    } else {
        Err(format!("pause failed: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- restart_emu (audit M10) ---------------------------------
    // Fake emulator scripts: one that stays up, one that exits
    // immediately, and a missing binary. Unix-only (shell
    // scripts + sleep), like the GUI's own pause signalling.

    #[cfg(unix)]
    struct RestartFixture {
        dir: std::path::PathBuf,
        firmware: String,
        log_path: String,
        emu: Arc<Mutex<EmuProc>>,
        emu_pid: EmuPid,
        console: Arc<ConsoleLog>,
        log_sink: Arc<Mutex<File>>,
        old_pid: u32,
    }

    #[cfg(unix)]
    fn restart_fixture(name: &str) -> RestartFixture {
        let dir =
            std::env::temp_dir().join(format!("esp-emu-gui-restart-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let firmware = dir.join("fw.bin");
        std::fs::write(&firmware, b"fake").unwrap();
        let log_path = dir.join("emu.log");
        std::fs::write(&log_path, "old run diagnostics\n").unwrap();
        let log_sink = Arc::new(Mutex::new(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap(),
        ));
        // The "old session": a long sleep standing in for esp-emu.
        let old = Command::new("sleep").arg("60").spawn().unwrap();
        let old_pid = old.id();
        RestartFixture {
            firmware: firmware.to_string_lossy().into_owned(),
            log_path: log_path.to_string_lossy().into_owned(),
            emu: Arc::new(Mutex::new(EmuProc { child: Some(old) })),
            emu_pid: {
                let slot: EmuPid = Arc::new(Mutex::new(None));
                store_emu_pid(&slot, Some(old_pid));
                slot
            },
            console: Arc::new(ConsoleLog::new(100)),
            log_sink,
            old_pid,
            dir,
        }
    }

    #[cfg(unix)]
    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn cfg_for(fx: &RestartFixture, esp_emu: String) -> EmuConfig {
        EmuConfig {
            esp_emu,
            chip: "esp32p4".to_string(),
            cosim_addr: "127.0.0.1:5597".to_string(),
            control_addr: "127.0.0.1:5556".to_string(),
            control_token: None,
            log_path: fx.log_path.clone(),
            jit: true,
            pacing: true,
            speed_limit: 1.0,
        }
    }

    #[cfg(unix)]
    fn old_child_running(fx: &RestartFixture) -> bool {
        fx.emu
            .lock()
            .unwrap()
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none()
    }

    #[cfg(unix)]
    fn cleanup(fx: &RestartFixture) {
        let mut proc = fx.emu.lock().unwrap();
        if let Some(c) = proc.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[cfg(unix)]
    #[test]
    fn restart_spawn_failure_leaves_old_session_and_log() {
        // Audit M10: a missing binary must not kill the running
        // session or truncate its log.
        let fx = restart_fixture("spawn-fail");
        let cfg = cfg_for(
            &fx,
            fx.dir
                .join("no-such-esp-emu")
                .to_string_lossy()
                .into_owned(),
        );
        let err = restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap_err();
        assert!(err.contains("spawn failed"), "{err}");
        assert!(old_child_running(&fx), "old session must survive");
        assert_eq!(emu_pid_value(&fx.emu_pid), fx.old_pid);
        assert_eq!(
            std::fs::read_to_string(&fx.log_path).unwrap(),
            "old run diagnostics\n"
        );
        cleanup(&fx);
    }

    #[cfg(unix)]
    #[test]
    fn restart_success_swaps_child_and_truncates_log() {
        let fx = restart_fixture("success");
        let script = write_script(&fx.dir, "fake-esp-emu", "#!/bin/sh\nexec sleep 60\n");
        let cfg = cfg_for(&fx, script);
        restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap();
        assert_ne!(emu_pid_value(&fx.emu_pid), fx.old_pid);
        assert!(old_child_running(&fx), "replacement must be up");
        // Log truncated for the new run (old diagnostics gone).
        assert_eq!(std::fs::read_to_string(&fx.log_path).unwrap(), "");
        cleanup(&fx);
    }

    #[cfg(unix)]
    #[test]
    fn restart_immediate_exit_preserves_log() {
        // A replacement that dies at once (twice: probe + retry
        // with ports free) fails the restart, but the old log
        // is preserved for diagnosis.
        let fx = restart_fixture("immediate-exit");
        let script = write_script(&fx.dir, "dying-esp-emu", "#!/bin/sh\nexit 3\n");
        let cfg = cfg_for(&fx, script);
        let err = restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap_err();
        assert!(err.contains("exited immediately"), "{err}");
        assert!(err.contains("log preserved"), "{err}");
        let log = std::fs::read_to_string(&fx.log_path).unwrap();
        assert!(log.contains("old run diagnostics"), "log: {log:?}");
        cleanup(&fx);
    }

    #[cfg(unix)]
    #[test]
    fn pause_refuses_recycled_pid_identity() {
        // Audit medium 20: a stored identity whose start
        // time/cmdline no longer matches must not be signalled.
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let slot = new_emu_pid(Some(&child));
        assert_eq!(emu_pid_value(&slot), child.id());
        // Verified identity pauses and resumes for real.
        assert!(set_paused(true, &slot).is_ok());
        assert!(set_paused(false, &slot).is_ok());
        // Tamper: same pid, wrong start time (the recycled-
        // pid shape) — refused, child left running.
        {
            let mut g = slot.lock().unwrap();
            g.as_mut().unwrap().start_time += 1;
        }
        let err = set_paused(true, &slot).unwrap_err();
        assert!(err.contains("identity changed"), "{err}");
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let state = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        assert_ne!(state, "T", "child must not be stopped");
        // Tampered cmdline likewise.
        store_emu_pid(&slot, Some(child.id()));
        {
            let mut g = slot.lock().unwrap();
            g.as_mut().unwrap().cmdline = b"other\0".to_vec();
        }
        assert!(set_paused(true, &slot).is_err());
        let _ = child.kill();
        let _ = child.wait();
    }
}

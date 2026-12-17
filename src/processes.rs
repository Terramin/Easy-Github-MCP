//! The other github-mcp processes on this machine - the MCP servers a client started and any
//! open TUI - so the TUI can show them and stop them, even the ones running in the background.

use sysinfo::{ProcessesToUpdate, System};

pub struct Instance {
    pub pid: u32,
    pub command: String,
    pub started: String,
    /// This very TUI - shown, but stopping it is just quitting.
    pub is_self: bool,
}

fn snapshot() -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_processes(ProcessesToUpdate::All, true);
    Some(system)
}

pub fn instances() -> Vec<Instance> {
    let Some(system) = snapshot() else { return Vec::new() };
    let own = std::process::id();
    let mut instances: Vec<Instance> = system
        .processes()
        .iter()
        .filter(|(_, process)| process.name().to_string_lossy().to_lowercase().contains("github-mcp"))
        .map(|(pid, process)| Instance {
            pid: pid.as_u32(),
            command: process.cmd().iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join(" "),
            started: chrono::DateTime::from_timestamp(process.start_time() as i64, 0)
                .map(|at| at.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                .unwrap_or_default(),
            is_self: pid.as_u32() == own,
        })
        .collect();
    instances.sort_by_key(|instance| instance.pid);
    instances
}

/// Stops a process even when it runs detached in the background: an OS kill, not a signal its
/// owner has to cooperate with.
pub fn stop(pid: u32) -> Result<String, String> {
    let system = snapshot().ok_or("could not read the process list")?;
    let process = system.process(sysinfo::Pid::from_u32(pid)).ok_or_else(|| format!("process {pid} is gone"))?;
    if process.kill() {
        Ok(format!("stopped github-mcp (pid {pid})"))
    } else {
        Err(format!("could not stop pid {pid} (permissions?)"))
    }
}

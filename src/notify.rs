//! Run logging and Windows Notification Center toast notifications.
//!
//! Logs are written to `%LOCALAPPDATA%\dev-cleanup\logs\YYYY-MM-DD.log` (auto-rotated after
//! 30 days) so nightly runs leave a readable trail even when nobody is watching the terminal.
//! Notifications use built-in Windows ToastNotificationManager via `powershell.exe` (no external
//! module or `toasty` binary required) so the summary persists in Action Center until morning.

use crate::engine::Report;
use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

const LOG_RETENTION_DAYS: u64 = 30;

/// Returns `%LOCALAPPDATA%\dev-cleanup\logs`.
pub fn log_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|d| d.join("dev-cleanup").join("logs"))
}

/// Appends a timestamped summary of `report` to today's log file and prunes logs older than
/// 30 days. Returns the log file path when written.
pub fn write_run_log(report: &Report) -> Result<PathBuf, String> {
    let dir = log_dir().ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create log dir: {e}"))?;

    prune_old_logs(&dir);

    let now = Local::now();
    let log_path = dir.join(format!("{}.log", now.format("%Y-%m-%d")));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("failed to open log file: {e}"))?;

    let mut body = format!(
        "[{}] {}\n",
        now.format("%Y-%m-%d %H:%M:%S"),
        report.summary()
    );
    if let (Some(before), Some(after)) = (report.free_before_bytes, report.free_after_bytes) {
        let delta_mb = (after as i128 - before as i128) / (1024 * 1024);
        let before_gb = before as f64 / (1024.0 * 1024.0 * 1024.0);
        let after_gb = after as f64 / (1024.0 * 1024.0 * 1024.0);
        body.push_str(&format!(
            "  Volume free: {before_gb:.1} GiB -> {after_gb:.1} GiB (delta {delta_mb:+} MB)\n"
        ));
    }
    if report.locked_skipped > 0 {
        body.push_str(&format!(
            "  Locked files skipped: {}\n",
            report.locked_skipped
        ));
    }
    for s in &report.skipped {
        body.push_str(&format!("  [~] {s}\n"));
    }
    for e in &report.errors {
        body.push_str(&format!("  [!] {e}\n"));
    }
    body.push('\n');

    file.write_all(body.as_bytes())
        .map_err(|e| format!("failed to write log file: {e}"))?;
    Ok(log_path)
}

fn prune_old_logs(dir: &PathBuf) {
    let cutoff = SystemTime::now() - Duration::from_secs(LOG_RETENTION_DAYS * 86_400);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("log") {
            continue;
        }
        if let Ok(meta) = fs::metadata(&p)
            && let Ok(modified) = meta.modified()
            && modified < cutoff
        {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Sends a persistent Windows Notification Center toast.
/// Prefers `toasty` if installed; otherwise invokes Windows PowerShell's built-in
/// `Windows.UI.Notifications.ToastNotificationManager` API.
pub fn send_toast(title: &str, message: &str) {
    if Command::new("toasty")
        .args([message, "-t", title])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }

    #[cfg(windows)]
    {
        let esc = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('\'', "''")
        };
        let t = esc(title);
        let m = esc(message);
        let ps_script = format!(
            "$null = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]; \
             $null = [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime]; \
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
             $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{t}</text><text>{m}</text></binding></visual></toast>'); \
             $toast = New-Object Windows.UI.Notifications.ToastNotification $xml; \
             $appId = '{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe'; \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)"
        );
        let _ = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps_script,
            ])
            .status();
    }
}

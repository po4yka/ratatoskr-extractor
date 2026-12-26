//! The Chromium process: its command line and its end.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStderr, Command};

use crate::ExecutorError;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
/// An error takes no further line from the output of Chromium after this many bytes.
const MAX_START_OUTPUT: usize = 2_000;

/// A running Chromium. Dropping it ends the process and removes its profile.
#[derive(Debug)]
pub(crate) struct Chromium {
    child: Child,
    profile: PathBuf,
}

impl Chromium {
    /// Starts Chromium with `proxy` for its own traffic and returns the address of its control connection.
    pub(crate) async fn start(
        binary: Option<&str>,
        proxy: &str,
    ) -> Result<(Self, String), ExecutorError> {
        let invalid = |error: std::io::Error| ExecutorError::InvalidLaunchConfig(error.to_string());
        let binary = match binary {
            Some(binary) => PathBuf::from(binary),
            None => chromiumoxide::detection::default_executable(
                chromiumoxide::detection::DetectionOptions::default(),
            )
            .map_err(ExecutorError::InvalidLaunchConfig)?,
        };
        let profile = std::env::temp_dir().join(format!(
            "ratatoskr-browser-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&profile).map_err(invalid)?;
        let mut command = Command::new(binary);
        command
            .args(arguments(proxy, &profile))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                std::fs::remove_dir_all(&profile).ok();
                return Err(invalid(error));
            }
        };
        let mut chromium = Self { child, profile };
        let address = tokio::time::timeout(LAUNCH_TIMEOUT, chromium.control_address())
            .await
            .unwrap_or_else(|_| Err("Chromium did not answer in time".to_owned()))
            .map_err(ExecutorError::InvalidLaunchConfig)?;
        Ok((chromium, address))
    }

    /// The error holds what Chromium said before it ended. No page is open yet, so that is about
    /// the start only.
    async fn control_address(&mut self) -> Result<String, String> {
        let mut said = String::new();
        if let Some(output) = self.child.stderr.take() {
            let mut lines = BufReader::new(output).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some((_, address)) = line.split_once("DevTools listening on ") {
                    // Chromium stops when nobody reads its output.
                    tokio::spawn(drain(lines));
                    return Ok(address.trim().to_owned());
                }
                if said.len() < MAX_START_OUTPUT {
                    said.push_str(line.trim());
                    said.push_str("; ");
                }
            }
        }
        Err(format!("Chromium ended at the start: {said}"))
    }

    pub(crate) fn kill(&mut self) {
        self.child.start_kill().ok();
    }
}

impl Drop for Chromium {
    fn drop(&mut self) {
        self.kill();
        // The profile can be removed when nobody writes to it. A killed process ends at once.
        for _ in 0..100 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&self.profile).ok();
    }
}

async fn drain(mut lines: Lines<BufReader<ChildStderr>>) {
    while let Ok(Some(_)) = lines.next_line().await {}
}

/// The sandbox of Chromium stays on: there is no `--no-sandbox` here, and none may be added.
fn arguments(proxy: &str, profile: &Path) -> Vec<String> {
    let mut arguments = [
        "--headless",
        "--remote-debugging-port=0",
        // Everything goes to the proxy, also the names that Chromium would connect to directly.
        "--proxy-bypass-list=<-loopback>",
        // The proxy resolves names. Chromium itself may not.
        "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
        // A proxy carries no UDP, so these two would go around it.
        "--disable-quic",
        "--webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        // Chromium would ask for https in place of http and show a warning when that fails.
        "--disable-features=HttpsUpgrades,HttpsFirstBalancedMode,HttpsFirstBalancedModeAutoEnable",
        // Traffic that no page asked for.
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-domain-reliability",
        "--disable-extensions",
        "--disable-sync",
        "--no-default-browser-check",
        "--no-first-run",
        "--no-pings",
        "--disable-breakpad",
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--disable-hang-monitor",
        "--disable-prompt-on-repost",
        "--enable-automation",
        "--hide-scrollbars",
        "--lang=en_US",
        "--mute-audio",
        "--password-store=basic",
        "--use-mock-keychain",
    ]
    .map(str::to_owned)
    .to_vec();
    arguments.push(format!("--proxy-server={proxy}"));
    arguments.push(format!("--user-data-dir={}", profile.display()));
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sandbox_of_chromium_stays_on() {
        let arguments = arguments("http://127.0.0.1:1", Path::new("/tmp/profile"));
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.contains("sandbox"))
        );
    }
}

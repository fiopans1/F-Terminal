use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

use crate::process::command;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempPayload {
    path: PathBuf,
}

impl TempPayload {
    fn create(body: &str) -> Result<Self> {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "f-terminal-forge-payload-{}-{id}.json",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&path)
            .with_context(|| format!("could not create temp payload {}", path.display()))?;
        file.write_all(body.as_bytes())
            .context("could not write forge payload")?;
        Ok(Self { path })
    }
}

impl Drop for TempPayload {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Authentication header used for a forge API.
pub enum Auth {
    Bearer(String),
    PrivateToken(String),
}

impl Auth {
    fn header(&self) -> String {
        match self {
            Self::Bearer(token) => format!("Authorization: Bearer {token}"),
            Self::PrivateToken(token) => format!("PRIVATE-TOKEN: {token}"),
        }
    }
}

/// Perform an authenticated GET request with curl.
///
/// The token is written to curl's stdin through `-H @-` so it never appears in
/// the process argument list.
pub fn get(
    url: &str,
    accept: &str,
    auth: Option<Auth>,
    service: &str,
    hint: &str,
) -> Result<String> {
    let mut command = command("curl");
    command.args([
        "-sS",
        "-L",
        "--max-time",
        "30",
        "--connect-timeout",
        "10",
        "-H",
        "User-Agent: f-terminal",
        "-H",
        &format!("Accept: {accept}"),
        "-w",
        "\n%{http_code}",
    ]);

    if auth.is_some() {
        command.args(["-H", "@-"]).stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command
        .arg(url)
        .spawn()
        .context("could not run curl; install curl to use remote reviews")?;

    if let Some(auth) = auth
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = writeln!(stdin, "{}", auth.header());
    }

    let output = child
        .wait_with_output()
        .context("could not wait for the forge request")?;

    if !output.status.success() {
        bail!(
            "the request to {service} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let response = String::from_utf8_lossy(&output.stdout);
    let Some((body, status)) = response.rsplit_once('\n') else {
        bail!("unexpected response from the {service} API");
    };
    let status = status.trim();

    if status != "200" {
        bail!(
            "the {service} API returned HTTP {status}{hint}: {}",
            body.trim()
        );
    }

    Ok(body.to_owned())
}

/// Perform an authenticated POST request with a JSON payload via curl.
///
/// The auth token is always passed on curl's stdin via `-H @-`, never in argv.
/// The JSON payload is passed via a short-lived temporary file (`--data-binary @<path>`).
pub fn post_json(
    url: &str,
    accept: &str,
    auth: Option<Auth>,
    json_body: &str,
    service: &str,
    hint: &str,
) -> Result<String> {
    let payload = TempPayload::create(json_body)?;
    let data_arg = format!("@{}", payload.path.display());

    let mut command = command("curl");
    command.args([
        "-sS",
        "-L",
        "-X",
        "POST",
        "--max-time",
        "30",
        "--connect-timeout",
        "10",
        "-H",
        "User-Agent: f-terminal",
        "-H",
        &format!("Accept: {accept}"),
        "-H",
        "Content-Type: application/json",
        "--data-binary",
        &data_arg,
        "-w",
        "\n%{http_code}",
    ]);

    if auth.is_some() {
        command.args(["-H", "@-"]).stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command
        .arg(url)
        .spawn()
        .context("could not run curl; install curl to create pull requests")?;

    if let Some(auth) = auth
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = writeln!(stdin, "{}", auth.header());
    }

    let output = child
        .wait_with_output()
        .context("could not wait for the forge request")?;

    if !output.status.success() {
        bail!(
            "the request to {service} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let response = String::from_utf8_lossy(&output.stdout);
    let Some((body, status)) = response.rsplit_once('\n') else {
        bail!("unexpected response from the {service} API");
    };
    let status = status.trim();

    if status != "200" && status != "201" {
        bail!(
            "the {service} API returned HTTP {status}{hint}: {}",
            body.trim()
        );
    }

    Ok(body.to_owned())
}

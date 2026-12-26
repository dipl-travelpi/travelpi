//! Runs the command-line tools the modules need (`nft`, `wg`, `ip`).

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;

/// None of the tools waits for anything, so this is only reached if something hangs.
const LIMIT: Duration = Duration::from_secs(5);

/// Runs a tool and returns what it prints. `input` goes to its standard input.
///
/// The error never contains `input` or, if there is one, the messages of the tool: `wg` repeats
/// a key it does not like.
pub async fn run(program: &str, args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start {program}: {error}"))?;
    let mut stdin = child.stdin.take();
    let work = async {
        if let (Some(stdin), Some(input)) = (&mut stdin, input) {
            // An error here means that the tool has ended early; its exit code says why.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
        drop(stdin);
        child.wait_with_output().await
    };
    let output = timeout(LIMIT, work)
        .await
        .map_err(|_| format!("{program} does not answer"))?
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let message = match input {
        Some(_) => "message left out".into(),
        None => String::from_utf8_lossy(&output.stderr).trim().to_string(),
    };
    Err(format!(
        "{program} {}: {}, {message}",
        args.join(" "),
        output.status
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn input_and_output_are_passed_on() {
        assert_eq!(run("cat", &[], Some("hello")).await.unwrap(), "hello");
    }

    #[tokio::test]
    async fn error_does_not_repeat_the_input() {
        let script = "read line; echo \"bad key: $line\" >&2; exit 1";
        let error = run("sh", &["-c", script], Some("made-up-key\n")).await;
        assert!(!error.unwrap_err().contains("made-up-key"));
        assert!(run("no-such-tool", &[], None).await.is_err());
    }
}

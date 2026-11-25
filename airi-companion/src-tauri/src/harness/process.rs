use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

async fn bounded(mut reader: impl AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    let mut buf = [0; 4096];
    let mut out = vec![];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n.min(24_000usize.saturating_sub(out.len()))]);
    }
    Ok(out)
}
pub async fn run(mut cmd: Command, input: Option<String>, seconds: u64) -> Result<String, String> {
    cmd.kill_on_drop(true)
        .creation_flags(0x08000000)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let job = crate::ChildProcessJob::new()?;
    let mut proc = cmd.spawn().map_err(|e| e.to_string())?;
    job.assign_handle(proc.raw_handle().ok_or("Missing process handle")?)?;
    let stdout = proc.stdout.take().unwrap();
    let stderr = proc.stderr.take().unwrap();
    let mut stdin = proc.stdin.take();
    let work = async {
        if let (Some(pipe), Some(data)) = (stdin.as_mut(), input) {
            pipe.write_all(data.as_bytes()).await?;
            pipe.flush().await?;
        }
        drop(stdin);
        let (o, e, status) = tokio::try_join!(bounded(stdout), bounded(stderr), proc.wait())?;
        Ok::<_, std::io::Error>((o, e, status))
    };
    let (o, e, status) = tokio::time::timeout(Duration::from_secs(seconds), work)
        .await
        .map_err(|_| "작업 시간이 초과됐습니다.")?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "exit {status}: {}",
            String::from_utf8_lossy(if e.is_empty() { &o } else { &e })
                .chars()
                .take(800)
                .collect::<String>()
        ));
    }
    Ok(String::from_utf8_lossy(&o)
        .trim()
        .chars()
        .take(5000)
        .collect())
}

pub async fn git(root: &std::path::Path, diff: bool, file: Option<&str>) -> Result<String, String> {
    let bin = std::path::PathBuf::from(
        std::env::var_os("ProgramFiles").ok_or("ProgramFiles unavailable")?,
    )
    .join("Git/cmd/git.exe");
    let mut c = Command::new(bin);
    c.current_dir(root).args([
        "--literal-pathspecs",
        "--no-pager",
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
    ]);
    if diff {
        c.args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
        ]);
        if file.is_none() {
            c.arg("--stat");
        }
        c.args(["--", file.unwrap_or(".")]);
    } else {
        c.args([
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=all",
            "--",
            ".",
        ]);
    }
    run(c, None, 10).await
}

pub async fn reviewed_command(root: &std::path::Path, command: &str) -> Result<String, String> {
    let mut c = Command::new(
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?)
            .join("System32/wsl.exe"),
    );
    let path = root.to_str().ok_or("Invalid workspace path")?;
    c.args([
        "--distribution",
        "Ubuntu-24.04",
        "--cd",
        path.trim_start_matches(r"\\?\"),
        "--exec",
        "/usr/bin/timeout",
        "--kill-after=2s",
        "30s",
        "/bin/bash",
        "--noprofile",
        "--norc",
        "-s",
    ]);
    run(c, Some(format!("{command}\n")), 50).await
}

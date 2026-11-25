// User-owned interactive terminal. This IPC is never included in an LLM tool schema.
use std::path::PathBuf;
use tokio::process::Command;

const BRIDGE: &str = r#"
import fcntl, json, os, subprocess, sys, time
line=json.loads(sys.stdin.buffer.readline())
sock=sys.argv[1]
session='companion'
target='='+session
tmux=['/usr/bin/tmux','-L',sock,'-f','/dev/null']
def call(*args, data=None, check=True):
    return subprocess.run(tmux+list(args),input=data,stdout=subprocess.PIPE,stderr=subprocess.PIPE,check=check)
def alive():
    return call('has-session','-t',target,check=False).returncode==0
def pane():
    return call('display-message','-p','-t',target,'#{pane_id}').stdout.decode().strip()
lockdir=os.path.expanduser('~/.cache/airi-companion')
os.makedirs(lockdir,mode=0o700,exist_ok=True)
try:
    with open(os.path.join(lockdir,sock+'.lock'),'a') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX)
        if not alive():
            if line: sys.exit('No active terminal. Open it with /terminal first.')
            call('new-session','-d','-s',session,'-x','100','-y','28','-c',os.path.expanduser('~'))
            time.sleep(.15)
        if line=='--close':
            call('kill-session','-t',target)
            print('WSL terminal closed.')
        else:
            dest=pane()
            if line=='--interrupt':
                call('send-keys','-t',dest,'C-c')
            elif line:
                call('load-buffer','-b','companion-input','-',data=line.encode('utf-8'))
                call('paste-buffer','-d','-b','companion-input','-t',dest)
                call('send-keys','-t',dest,'Enter')
            if line: time.sleep(.35)
            if alive():
                result=call('capture-pane','-p','-t',pane(),'-S','-12').stdout.decode('utf-8','replace').rstrip()
                print(result[-4400:] or '(waiting for terminal output)')
            else: print('WSL terminal closed.')
except subprocess.CalledProcessError as e:
    sys.exit(e.stderr.decode('utf-8','replace').strip() or 'tmux failed')
"#;

async fn exchange(input: &str, socket: &str) -> Result<String, String> {
    if input.len() > 8192 || input.chars().any(char::is_control) {
        return Err("터미널에는 한 번에 한 줄(8 KiB 이하)을 입력해 주세요.".into());
    }
    let path = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?)
        .join("System32/wsl.exe");
    let mut command = Command::new(path);
    command.args([
        "--distribution",
        "Ubuntu-24.04",
        "--cd",
        "~",
        "--exec",
        "/usr/bin/python3",
        "-c",
        BRIDGE,
        socket,
    ]);
    let payload = format!(
        "{}\n",
        serde_json::to_string(input).map_err(|e| e.to_string())?
    );
    crate::harness::process::run(command, Some(payload), 35).await
}

#[tauri::command]
pub async fn manual_terminal(input: String) -> Result<String, String> {
    exchange(&input, "airi-companion-terminal").await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires WSL and tmux; uses only a disposable shell and printf"]
    async fn retains_shell_state() {
        let socket = format!("airi-terminal-test-{}", std::process::id());
        let result = async {
            exchange("", &socket).await?;
            exchange("export COMPANION_FIXTURE=12345678", &socket).await?;
            exchange("", &socket).await?;
            exchange("printf 'RESULT=%s\\n' \"$COMPANION_FIXTURE\"", &socket).await?;
            let output = exchange("", &socket).await?;
            Ok::<bool, String>(output.contains("RESULT=12345678"))
        }
        .await;
        let closed = exchange("--close", &socket).await;
        assert!(result.unwrap());
        assert!(closed.is_ok());
        assert!(exchange("printf should-not-run", &socket).await.is_err());
    }
}

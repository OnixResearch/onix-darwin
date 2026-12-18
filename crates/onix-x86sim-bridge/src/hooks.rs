// SPDX-License-Identifier: Apache-2.0

//! Safe asynchronous external hook spawning (`--on-drop-cmd`, `--on-screenshot-cmd`,
//! `--on-palette-cmd`) using POSIX shlex tokenization and `Command` (`shell=False`).

use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

/// POSIX-compatible shell-style tokenizer matching Python's `shlex.split`.
pub fn shlex_split(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
        } else if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        current.push(next);
                        chars.next();
                    } else if next == '\n' {
                        chars.next();
                    } else {
                        current.push('\\');
                    }
                } else {
                    return Err("no closing quotation".to_string());
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '\'' => {
                    in_single = true;
                    has_token = true;
                }
                '"' => {
                    in_double = true;
                    has_token = true;
                }
                '\\' => {
                    has_token = true;
                    if let Some(next) = chars.next() {
                        if next != '\n' {
                            current.push(next);
                        }
                    } else {
                        return Err("no escaped character".to_string());
                    }
                }
                c if c.is_whitespace() => {
                    if has_token {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                c => {
                    current.push(c);
                    has_token = true;
                }
            }
        }
    }

    if in_single || in_double {
        return Err("no closing quotation".to_string());
    }
    if has_token {
        args.push(current);
    }
    Ok(args)
}

/// Safely spawn a configured hook command asynchronously without invoking a shell.
/// Extra arguments are appended verbatim as separate argv entries, preventing
/// shell injection even with spaces or shell metacharacters.
pub fn spawn_hook_cmd(cmd: Option<&str>, extra_args: &[&str], label: &str) -> Option<Child> {
    let raw_cmd = cmd.filter(|s| !s.is_empty())?;
    let mut argv = match shlex_split(raw_cmd) {
        Ok(v) => v,
        Err(exc) => {
            eprintln!("[x86sim-bridge] invalid {label} {raw_cmd:?}: {exc}");
            return None;
        }
    };
    if argv.is_empty() {
        return None;
    }
    for arg in extra_args {
        argv.push((*arg).to_string());
    }

    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    match command.spawn() {
        Ok(child) => Some(child),
        Err(exc) => {
            eprintln!("[x86sim-bridge] {label} spawn failed ({}): {exc}", argv[0]);
            None
        }
    }
}

pub fn spawn_drop_cmd(cmd: Option<&str>, file_path: &str) -> Option<Child> {
    if file_path.is_empty() {
        return None;
    }
    spawn_hook_cmd(cmd, &[file_path], "--on-drop-cmd")
}

pub fn spawn_screenshot_cmd(cmd: Option<&str>, png_path: &str) -> Option<Child> {
    if png_path.is_empty() {
        return None;
    }
    spawn_hook_cmd(cmd, &[png_path], "--on-screenshot-cmd")
}

pub fn spawn_palette_cmd(cmd: Option<&str>) -> Option<Child> {
    spawn_hook_cmd(cmd, &[], "--on-palette-cmd")
}

/// Reap finished child processes without blocking.
pub fn reap_finished_children(children: &mut Vec<Child>) {
    children.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_handles_quotes_and_escapes() {
        assert_eq!(
            shlex_split("python3 '/tmp/my hook.py' --tag \"wayland drop\" a\\ b").expect("split"),
            vec!["python3", "/tmp/my hook.py", "--tag", "wayland drop", "a b"]
        );
        assert!(shlex_split("echo 'unterminated").is_err());
        assert!(shlex_split("echo \"unterminated").is_err());
    }

    #[test]
    fn spawn_drop_cmd_avoids_shell_injection() {
        let dir = std::env::temp_dir().join(format!("onix-hook-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let marker = dir.join("pwned");
        let _ = std::fs::remove_file(&marker);
        let tricky = format!("photo (1); touch {}", marker.display());
        let mut child = spawn_drop_cmd(Some("/bin/sh -c true --"), &tricky)
            .or_else(|| spawn_drop_cmd(Some("true"), &tricky))
            .expect("spawn true");
        let status = child.wait().expect("wait");
        assert!(status.success());
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

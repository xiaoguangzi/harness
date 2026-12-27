//! A user-operated, local interactive shell. Never connected to the model tool registry.
use anyhow::Result;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::Path,
};
use tokio::sync::mpsc;

pub struct Terminal {
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    pub output: mpsc::Receiver<Vec<u8>>,
    input: mpsc::Sender<Vec<u8>>,
}

impl Terminal {
    pub fn start(cwd: &Path) -> Result<Self> {
        let pair = native_pty_system().openpty(PtySize::default())?;
        let shell = std::env::var_os("SHELL")
            .filter(|s| Path::new(s).is_absolute())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut command = CommandBuilder::new(shell);
        command.env_clear();
        for key in [
            "SHELL",
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_CTYPE",
            "TMPDIR",
            "SSH_AUTH_SOCK",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        command.env("PWD", cwd);
        command.arg("-i");
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(command)?;
        let (tx, output) = mpsc::channel(32);
        let (input, mut rx) = mpsc::channel::<Vec<u8>>(32);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.blocking_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            while let Some(data) = rx.blocking_recv() {
                if writer.write_all(&data).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            master: pair.master,
            output,
            input,
        })
    }
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master.resize(PtySize {
            cols: cols.clamp(2, 500),
            rows: rows.clamp(1, 300),
            ..Default::default()
        })
    }
    pub fn write(&self, bytes: Vec<u8>) -> Result<()> {
        self.input.try_send(bytes)?;
        Ok(())
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(group) = self.master.process_group_leader().filter(|g| *g > 1) {
            // SAFETY: the group is the foreground job of this private PTY.
            unsafe {
                libc::kill(-group, libc::SIGHUP);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

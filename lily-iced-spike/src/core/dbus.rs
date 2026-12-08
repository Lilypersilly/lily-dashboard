#![allow(dead_code)]

use std::sync::{Mutex, OnceLock};

use iced::futures::SinkExt;
use iced::{stream, Subscription};
use zbus::interface;

pub const DBUS_SERVICE_NAME: &str = "com.lily.dashboard.iced";
pub const DBUS_OBJECT_PATH: &str = "/com/lily/dashboard/Iced";
pub const DBUS_INTERFACE_NAME: &str = "com.lily.dashboard.Iced";
pub const RELOAD_ENV_VAR: &str = "LILY_ICED_RELOAD";

static DBUS_RELEASE_TX: OnceLock<Mutex<Option<iced::futures::channel::oneshot::Sender<()>>>> =
    OnceLock::new();

pub fn release_instance() {
    if let Some(lock) = DBUS_RELEASE_TX.get() {
        if let Ok(mut guard) = lock.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(());
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Toggle,
    Open,
    Close,
    Tab(String),
    Shell(String),
    Theme { key: String, dash_only: bool },
    Osd { kind: String, value: Option<String> },
    Notifications,
    Dnd,
    Switcher { action: String },
}

static STARTUP_COMMANDS: OnceLock<Mutex<Vec<CliCommand>>> = OnceLock::new();

pub fn set_startup_commands(cmds: Vec<CliCommand>) {
    let lock = STARTUP_COMMANDS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut guard) = lock.lock() {
        *guard = cmds;
    }
}

pub fn take_startup_commands() -> Vec<CliCommand> {
    let lock = STARTUP_COMMANDS.get_or_init(|| Mutex::new(Vec::new()));
    lock.lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default()
}

/// Parses CLI arguments matching parent `lily-dashboard` conventions.
pub fn parse_cli_args(args: &[String]) -> Vec<CliCommand> {
    let mut cmds = Vec::new();
    let dash_only = args.iter().any(|a| a == "--dash-only");
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--toggle" => cmds.push(CliCommand::Toggle),
            "--open" => cmds.push(CliCommand::Open),
            "--close" => cmds.push(CliCommand::Close),
            "--notifications" => cmds.push(CliCommand::Notifications),
            "--dnd" => cmds.push(CliCommand::Dnd),
            "--switcher-prev" => cmds.push(CliCommand::Switcher {
                action: "prev".to_string(),
            }),
            "--dash-only" => {}
            "--tab" => {
                if let Some(tab) = args.get(i + 1).filter(|s| !s.starts_with('-')) {
                    cmds.push(CliCommand::Tab(tab.clone()));
                    i += 1;
                }
            }
            "--shell" => {
                if let Some(shell) = args.get(i + 1).filter(|s| !s.starts_with('-')) {
                    cmds.push(CliCommand::Shell(shell.clone()));
                    i += 1;
                }
            }
            "--theme" => {
                if let Some(key) = args.get(i + 1).filter(|s| !s.starts_with('-')) {
                    cmds.push(CliCommand::Theme {
                        key: key.clone(),
                        dash_only,
                    });
                    i += 1;
                }
            }
            "--osd" => {
                let kind = args
                    .get(i + 1)
                    .filter(|s| !s.starts_with('-'))
                    .cloned()
                    .unwrap_or_else(|| "volume".to_string());
                if args.get(i + 1).is_some_and(|s| !s.starts_with('-')) {
                    i += 1;
                }
                let value = args.get(i + 1).filter(|s| !s.starts_with('-')).cloned();
                if value.is_some() {
                    i += 1;
                }
                cmds.push(CliCommand::Osd { kind, value });
            }
            "--switcher" => {
                let action = args
                    .get(i + 1)
                    .filter(|s| matches!(s.as_str(), "next" | "prev" | "close"))
                    .cloned()
                    .unwrap_or_else(|| "next".to_string());
                if args
                    .get(i + 1)
                    .is_some_and(|s| matches!(s.as_str(), "next" | "prev" | "close"))
                {
                    i += 1;
                }
                cmds.push(CliCommand::Switcher { action });
            }
            _ => {
                if let Some(val) = arg.strip_prefix("--tab=") {
                    cmds.push(CliCommand::Tab(val.to_string()));
                } else if let Some(val) = arg.strip_prefix("--shell=") {
                    cmds.push(CliCommand::Shell(val.to_string()));
                } else if let Some(val) = arg.strip_prefix("--theme=") {
                    cmds.push(CliCommand::Theme {
                        key: val.to_string(),
                        dash_only,
                    });
                } else if let Some(val) = arg.strip_prefix("--switcher=") {
                    cmds.push(CliCommand::Switcher {
                        action: val.to_string(),
                    });
                }
            }
        }
        i += 1;
    }
    cmds
}

/// Attempts to forward CLI arguments to an already-running `com.lily.dashboard.iced` instance.
/// Returns `true` if a running instance handled the command and this process should exit.
pub fn try_forward_to_running_instance(args: &[String]) -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let forward_args = if args.is_empty() {
        vec!["--toggle".to_string()]
    } else {
        args.to_vec()
    };
    conn.call_method(
        Some(DBUS_SERVICE_NAME),
        DBUS_OBJECT_PATH,
        Some(DBUS_INTERFACE_NAME),
        "DispatchCommand",
        &(forward_args,),
    )
    .is_ok()
}

struct CliReceiverIface {
    tx: iced::futures::channel::mpsc::UnboundedSender<CliCommand>,
}

#[interface(name = "com.lily.dashboard.Iced")]
impl CliReceiverIface {
    async fn dispatch_command(&self, args: Vec<String>) -> String {
        let cmds = parse_cli_args(&args);
        let count = cmds.len();
        for cmd in cmds {
            let _ = self.tx.unbounded_send(cmd);
        }
        format!("ok:{}", count)
    }
}

/// Subscribes to single-instance D-Bus CLI commands on `com.lily.dashboard.iced`.
pub fn listen_cli_commands() -> Subscription<CliCommand> {
    Subscription::run(cli_dbus_stream)
}

fn async_sleep_ms(ms: u64) -> impl iced::futures::Future<Output = ()> {
    async move {
        let (tx, rx) = iced::futures::channel::oneshot::channel::<()>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
}

fn cli_dbus_stream() -> impl iced::futures::Stream<Item = CliCommand> {
    stream::channel(
        32,
        |mut output: iced::futures::channel::mpsc::Sender<CliCommand>| async move {
            use iced::futures::future::{select, Either};
            use iced::futures::StreamExt;
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<CliCommand>();
            let (rel_tx, rel_rx) = iced::futures::channel::oneshot::channel::<()>();
            if let Ok(mut guard) = DBUS_RELEASE_TX.get_or_init(|| Mutex::new(None)).lock() {
                *guard = Some(rel_tx);
            }

            let mut conn = None;
            for attempt in 0..10 {
                let res = match zbus::connection::Builder::session() {
                    Ok(b) => match b
                        .name(DBUS_SERVICE_NAME)
                        .and_then(|b| b.serve_at(DBUS_OBJECT_PATH, CliReceiverIface { tx: tx.clone() }))
                    {
                        Ok(b) => b.build().await,
                        Err(err) => Err(err),
                    },
                    Err(err) => Err(err),
                };
                match res {
                    Ok(c) => {
                        conn = Some(c);
                        break;
                    }
                    Err(err) => {
                        if attempt == 9 {
                            eprintln!("[lily-iced] D-Bus service registration skipped: {}", err);
                        } else {
                            async_sleep_ms(50).await;
                        }
                    }
                }
            }

            if conn.is_none() {
                // Keep stream parked cleanly without busy-looping if D-Bus failed.
                iced::futures::future::pending::<()>().await;
                return;
            }

            let mut rel_rx = rel_rx;
            loop {
                let next_fut = rx.next();
                iced::futures::pin_mut!(next_fut);
                match select(next_fut, &mut rel_rx).await {
                    Either::Left((Some(cmd), _)) => {
                        if output.send(cmd).await.is_err() {
                            break;
                        }
                    }
                    Either::Left((None, _)) | Either::Right(_) => break,
                }
            }
            drop(conn);
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_cli_flags() {
        let args: Vec<String> = vec![
            "--toggle",
            "--open",
            "--close",
            "--tab",
            "music",
            "--shell",
            "default",
            "--theme",
            "rose_pine",
            "--dash-only",
            "--osd",
            "volume",
            "45",
            "--notifications",
            "--dnd",
            "--switcher",
            "next",
            "--switcher-prev",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let cmds = parse_cli_args(&args);
        assert_eq!(
            cmds,
            vec![
                CliCommand::Toggle,
                CliCommand::Open,
                CliCommand::Close,
                CliCommand::Tab("music".into()),
                CliCommand::Shell("default".into()),
                CliCommand::Theme {
                    key: "rose_pine".into(),
                    dash_only: true
                },
                CliCommand::Osd {
                    kind: "volume".into(),
                    value: Some("45".into())
                },
                CliCommand::Notifications,
                CliCommand::Dnd,
                CliCommand::Switcher {
                    action: "next".into()
                },
                CliCommand::Switcher {
                    action: "prev".into()
                },
            ]
        );
    }
}

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use iced::futures::SinkExt;
use iced::{stream, Subscription};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::core::{lily_config_dir, xdg_config_dir};

#[derive(Clone, Debug)]
pub enum StyleWatchEvent {
    Changed(PathBuf),
}

pub fn watch_style_packages() -> Subscription<StyleWatchEvent> {
    Subscription::run(style_watcher_stream)
}

fn style_watcher_stream() -> impl iced::futures::Stream<Item = StyleWatchEvent> {
    stream::channel(
        32,
        |mut output: iced::futures::channel::mpsc::Sender<StyleWatchEvent>| async move {
            let (fs_tx, fs_rx) = mpsc::channel::<PathBuf>();
            let (mut async_tx, mut async_rx) = iced::futures::channel::mpsc::channel::<PathBuf>(32);

            std::thread::spawn(move || {
                let mut watcher: Option<RecommendedWatcher> = notify::recommended_watcher(
                    move |res: Result<Event, notify::Error>| {
                        if let Ok(event) = res {
                            if let Some(path) = event.paths.into_iter().next() {
                                let _ = fs_tx.send(path);
                            }
                        }
                    },
                )
                .ok();

                if let Some(ref mut w) = watcher {
                    let styles_dir = lily_config_dir().join("styles");
                    let themes_dir = lily_config_dir().join("themes");
                    let theme_switch_dir = xdg_config_dir().join("theme-switch");
                    let _ = std::fs::create_dir_all(&styles_dir);
                    let _ = std::fs::create_dir_all(&themes_dir);
                    let _ = w.watch(&styles_dir, RecursiveMode::Recursive);
                    let _ = w.watch(&themes_dir, RecursiveMode::Recursive);
                    if theme_switch_dir.is_dir() {
                        let _ = w.watch(&theme_switch_dir, RecursiveMode::NonRecursive);
                    }
                }

                let mut last_emit = Instant::now() - Duration::from_secs(10);
                while let Ok(first) = fs_rx.recv() {
                    std::thread::sleep(Duration::from_millis(120));
                    let mut latest = first;
                    while let Ok(more) = fs_rx.try_recv() {
                        latest = more;
                    }
                    if last_emit.elapsed() >= Duration::from_millis(150) {
                        last_emit = Instant::now();
                        if async_tx.try_send(latest).is_err() {
                            break;
                        }
                    }
                }
                drop(watcher);
            });

            use iced::futures::StreamExt;
            while let Some(path) = async_rx.next().await {
                if output.send(StyleWatchEvent::Changed(path)).await.is_err() {
                    break;
                }
            }
        },
    )
}

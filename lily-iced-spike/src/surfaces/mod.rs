#![allow(dead_code)]

pub mod media_popout;
pub mod notifications;
pub mod osd;
pub mod polkit;
pub mod popout;
pub mod stickies;
pub mod switcher;

use std::time::Duration;

/// One-shot async sleep compatible with Iced's `smol` executor without polling or busy-looping.
pub async fn async_sleep(duration: Duration) {
    let (tx, rx) = iced::futures::channel::oneshot::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(duration);
        let _ = tx.send(());
    });
    let _ = rx.await;
}

#![allow(dead_code)]

pub mod session;
pub mod tray;
pub mod vim;
pub mod weather;

use iced::Task;

/// Runs a blocking operation on an OS thread without stalling the async `smol` executor
/// or the Iced UI thread.
pub fn spawn_blocking_task<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Task<T> {
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let res = work();
                let _ = tx.send(res);
            });
            rx.await
                .expect("blocking task worker thread panicked before sending result")
        },
        std::convert::identity,
    )
}

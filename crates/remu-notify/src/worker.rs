//! A thread of its own for the systems whose calls wait.
//!
//! A toast is a round trip to another process on Windows and on Linux, and one
//! that does not answer must not hold up the window.

use std::sync::mpsc::{self, Receiver, Sender};

use super::{Access, Event, Note, Notifier, Shared};

pub enum Order {
    Look,
    Show(Note),
    Withdraw(&'static str),
}

pub struct Worker {
    orders: Sender<Order>,
    shared: Shared,
}

impl Worker {
    /// `run` is the thread: it takes orders until there are no more.
    pub fn start(
        shared: Shared,
        run: impl FnOnce(Receiver<Order>, Shared) + Send + 'static,
    ) -> Box<dyn Notifier> {
        let (orders, taken) = mpsc::channel();
        let theirs = shared.clone();
        let thread = std::thread::Builder::new()
            .name("remu-notify".into())
            .spawn(move || run(taken, theirs));
        if let Err(err) = thread {
            tracing::warn!(%err, "no thread for notifications");
            shared.found(Access::Unavailable);
        }
        Box::new(Self { orders, shared })
    }
}

impl Notifier for Worker {
    fn access(&self) -> Access {
        self.shared.access()
    }

    fn look_again(&self) {
        let _ = self.orders.send(Order::Look);
    }

    /// Neither system has a question to put.
    fn ask(&self) {}

    fn show(&self, note: Note) {
        if let Err(mpsc::SendError(Order::Show(note))) = self.orders.send(Order::Show(note)) {
            self.shared.tell(Event::Failed(note));
        }
    }

    fn withdraw(&self, tag: &'static str) {
        let _ = self.orders.send(Order::Withdraw(tag));
    }
}

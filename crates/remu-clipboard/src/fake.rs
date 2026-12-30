//! A clipboard in memory, and somebody who copies things onto it, for tests:
//! the one in use is never theirs to touch.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{Clipboard, ClipboardError, Content, Kinds, Picture, Reading, MAX_TEXT_BYTES};

#[derive(Debug, Default)]
struct Inside {
    content: Option<Content>,
    change: u64,
    counts: bool,
    asks: bool,
    reads: usize,
    /// How long a change goes uncounted.
    late: Duration,
    uncounted: Vec<Instant>,
}

impl Inside {
    fn changed(&mut self) {
        self.uncounted.push(Instant::now() + self.late);
    }

    fn count(&mut self) -> u64 {
        let now = Instant::now();
        let before = self.uncounted.len();
        self.uncounted.retain(|counted_at| *counted_at > now);
        self.change += (before - self.uncounted.len()) as u64;
        self.change
    }
}

#[derive(Debug, Clone)]
pub struct FakeClipboard(Arc<Mutex<Inside>>);

impl Default for FakeClipboard {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Inside {
            counts: true,
            ..Inside::default()
        })))
    }
}

impl FakeClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// One on a system that does not say when it changed.
    pub fn that_does_not_count() -> Self {
        let clipboard = Self::new();
        clipboard.inside(|i| i.counts = false);
        clipboard
    }

    /// One like X11's: a change is counted `late` after it was made, and a
    /// picture comes back packed by somebody else.
    pub fn that_counts_after(late: Duration) -> Self {
        let clipboard = Self::new();
        clipboard.inside(|i| i.late = late);
        clipboard
    }

    fn inside<T>(&self, f: impl FnOnce(&mut Inside) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// macOS asks about every read from here on, or stops asking.
    pub fn asks(&self, asks: bool) {
        self.inside(|i| i.asks = asks);
    }

    /// Another program copies something.
    pub fn copy(&self, content: Content) {
        self.inside(|i| {
            i.content = Some(content);
            i.changed();
        });
    }

    pub fn content(&self) -> Option<Content> {
        self.inside(|i| i.content.clone())
    }

    /// How often it has been read.
    pub fn reads(&self) -> usize {
        self.inside(|i| i.reads)
    }
}

impl Clipboard for FakeClipboard {
    fn change(&mut self) -> Option<u64> {
        self.inside(|i| i.counts.then(|| i.count()))
    }

    fn kinds(&mut self) -> Option<Kinds> {
        self.inside(|i| {
            i.counts.then_some(Kinds {
                text: matches!(i.content, Some(Content::Text(_) | Content::Files(_))),
                picture: matches!(i.content, Some(Content::Picture(_))),
                files: matches!(i.content, Some(Content::Files(_))),
            })
        })
    }

    fn reading(&mut self) -> Reading {
        if self.inside(|i| i.asks) {
            Reading::Asks
        } else {
            Reading::Free
        }
    }

    fn read(&mut self) -> Result<Option<Content>, ClipboardError> {
        self.inside(|i| {
            i.reads += 1;
            match &i.content {
                Some(Content::Text(text)) if text.len() > MAX_TEXT_BYTES => {
                    Err(ClipboardError::TextTooLarge)
                }
                Some(Content::Picture(picture)) if !i.late.is_zero() => {
                    let (width, height) = (picture.width() as usize, picture.height() as usize);
                    let packed = Picture::from_pixels(width, height, &picture.pixels()?)?;
                    Ok(Some(Content::Picture(packed)))
                }
                content => Ok(content.clone()),
            }
        })
    }

    fn write(&mut self, content: &Content) -> Result<(), ClipboardError> {
        self.copy(content.clone());
        Ok(())
    }
}

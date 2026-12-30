//! Samples on their way between two threads that must not wait for each other.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// A queue with one writer and one reader, neither of which ever blocks,
/// allocates or takes a lock, as the callbacks of an audio device demand.
///
/// The slots are atomics holding the bits of a float each. That costs nothing
/// measurable at a hundred thousand samples a second and keeps the queue free
/// of unsafe code: a second writer would make a mess of the sound and nothing
/// worse.
#[derive(Debug)]
pub struct Ring {
    slots: Box<[AtomicU32]>,
    /// Counts of samples ever read and written. They wrap, which is why the
    /// number of slots is a power of two.
    read: AtomicUsize,
    written: AtomicUsize,
}

impl Ring {
    /// Room for at least `samples`.
    pub fn new(samples: usize) -> Self {
        let slots = samples.max(1).next_power_of_two();
        Self {
            slots: (0..slots).map(|_| AtomicU32::new(0)).collect(),
            read: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
        }
    }

    /// Samples waiting to be read.
    pub fn len(&self) -> usize {
        let read = self.read.load(Ordering::Acquire);
        let written = self.written.load(Ordering::Acquire);
        written.wrapping_sub(read).min(self.slots.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes all of `samples`, or none of them when there is no room: half a
    /// chunk would swap left and right for everything after it.
    pub fn push(&self, samples: &[f32]) -> bool {
        let written = self.written.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        if written.wrapping_sub(read) + samples.len() > self.slots.len() {
            return false;
        }
        let mask = self.slots.len() - 1;
        for (offset, sample) in samples.iter().enumerate() {
            let slot = &self.slots[written.wrapping_add(offset) & mask];
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.written
            .store(written.wrapping_add(samples.len()), Ordering::Release);
        true
    }

    /// Reads into the start of `out` and returns how much of it was filled.
    pub fn pop(&self, out: &mut [f32]) -> usize {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        let count = written.wrapping_sub(read).min(out.len());
        let mask = self.slots.len() - 1;
        for (offset, sample) in out[..count].iter_mut().enumerate() {
            let slot = &self.slots[read.wrapping_add(offset) & mask];
            *sample = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        self.read.store(read.wrapping_add(count), Ordering::Release);
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn samples_come_out_in_the_order_they_went_in_across_the_end_of_the_buffer() {
        let ring = Ring::new(8);
        let mut out = [0.0; 6];
        let mut next = 0.0;
        for _ in 0..20 {
            let chunk: Vec<f32> = (0..6).map(|n| next + n as f32).collect();
            assert!(ring.push(&chunk));
            assert_eq!(ring.pop(&mut out), 6);
            assert_eq!(out.as_slice(), chunk);
            next += 6.0;
        }
    }

    #[test]
    fn a_chunk_that_does_not_fit_is_refused_whole() {
        let ring = Ring::new(8);
        assert!(ring.push(&[1.0; 6]));
        assert!(!ring.push(&[2.0; 4]));
        assert_eq!(ring.len(), 6);
        assert!(ring.push(&[3.0; 2]));
        let mut out = [0.0; 16];
        assert_eq!(ring.pop(&mut out), 8);
        assert_eq!(&out[..8], &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 3.0, 3.0]);
        assert_eq!(ring.pop(&mut out), 0);
    }

    #[test]
    fn two_threads_lose_and_reorder_nothing() {
        const TOTAL: usize = 200_000;
        let ring = Arc::new(Ring::new(1024));
        let writer = Arc::clone(&ring);
        let written = std::thread::spawn(move || {
            let mut at = 0;
            while at < TOTAL {
                let chunk: Vec<f32> = (at..(at + 100).min(TOTAL)).map(|n| n as f32).collect();
                if writer.push(&chunk) {
                    at += chunk.len();
                } else {
                    std::thread::yield_now();
                }
            }
        });
        let (mut expected, mut out) = (0, [0.0; 64]);
        while expected < TOTAL {
            let count = ring.pop(&mut out);
            for sample in &out[..count] {
                assert_eq!(*sample, expected as f32);
                expected += 1;
            }
        }
        written.join().unwrap();
    }
}

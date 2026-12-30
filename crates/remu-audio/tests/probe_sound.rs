#![cfg(target_os = "windows")]
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Something else on this computer is playing A4.
#[test]
fn a_note_another_program_plays_is_heard() {
    let ring = Arc::new(remu_audio::ring::Ring::new(1 << 20));
    let mut source = remu_audio::capture::system_sound()(&ring).expect("the capture starts");
    let started = Instant::now();
    std::thread::sleep(Duration::from_secs(3));
    source.check().expect("and keeps going");
    let seconds = started.elapsed().as_secs_f64();
    let rate = source.sample_rate();
    let mut samples = vec![0.0f32; ring.len()];
    let got = ring.pop(&mut samples);
    let left: Vec<f32> = samples[..got].iter().step_by(2).copied().collect();
    let peak = left.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let note = crossings as f64 / (left.len() as f64 / f64::from(rate));
    println!("{} frames at {rate} in {seconds:.2} s, peak {peak:.3}, about {note:.0} Hz", left.len());
    assert!(left.len() as f64 > f64::from(rate) * 2.0, "too little sound");
    assert!(peak > 0.05, "silence");
    assert!((note - 440.0).abs() < 15.0, "not the note that is playing");
}

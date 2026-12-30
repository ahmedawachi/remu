//! ScreenCaptureKit, in a stream of its own beside the one with the picture.
//!
//! It is the only way to the system's sound that needs nothing beyond the
//! permission a Mac sharing its screen has already given. The one CoreAudio
//! offers has a permission of its own, and only from macOS 14.2.

#![allow(unsafe_code)]

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{null_mut, NonNull};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM, AudioBuffer,
    AudioBufferList,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime,
    CMTimeFlags,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType,
};

use super::SoundSource;
use crate::ring::Ring;
use crate::{AudioError, CHANNELS, SAMPLE_RATE};

/// How long the system may take to answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// Buffers there is room for in what the system hands over. It is asked for
/// two channels, so two is all there ever are.
const BUFFERS: usize = 8;

struct Heard {
    ring: Arc<Ring>,
    /// Why the stream has stopped, once it has.
    stopped: Mutex<Option<AudioError>>,
}

impl Heard {
    fn stop(&self, why: AudioError) {
        self.stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(why);
    }
}

define_class!(
    // SAFETY: NSObject has no requirements of its subclasses, and this one does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RemuSoundListener"]
    #[ivars = Heard]
    struct Listener;

    // SAFETY: the protocol asks for nothing.
    unsafe impl NSObjectProtocol for Listener {}

    // SAFETY: the signature is the protocol's.
    unsafe impl SCStreamOutput for Listener {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn heard(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            let heard = self.ivars();
            // The caller is not Rust, and unwinding into it ends the process.
            let queued = catch_unwind(AssertUnwindSafe(|| queue(sample, &heard.ring)));
            if let Ok(Err(why)) = queued {
                heard.stop(why);
            }
        }
    }

    // SAFETY: the signature is the protocol's.
    unsafe impl SCStreamDelegate for Listener {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().stop(AudioError::Backend(
                error.localizedDescription().to_string(),
            ));
        }
    }
);

impl Listener {
    fn new(ring: Arc<Ring>) -> Retained<Self> {
        let listener = Self::alloc().set_ivars(Heard {
            ring,
            stopped: Mutex::new(None),
        });
        // SAFETY: NSObject's `init` takes nothing and returns the object.
        unsafe { msg_send![super(listener), init] }
    }
}

/// Queues the sound in one sample buffer.
fn queue(sample: &CMSampleBuffer, ring: &Ring) -> Result<(), AudioError> {
    // SAFETY: the buffer is valid for the length of the callback.
    let Some(format) = (unsafe { sample.format_description() }) else {
        return Ok(());
    };
    // SAFETY: the description is retained above; the pointer into it is null or
    // good for as long.
    let format = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref() };
    let Some(format) = format else {
        return Ok(());
    };
    let float = format.mFormatFlags & kAudioFormatFlagIsFloat != 0;
    if format.mFormatID != kAudioFormatLinearPCM
        || !float
        || format.mBitsPerChannel != 32
        || format.mSampleRate != f64::from(SAMPLE_RATE)
    {
        return Err(AudioError::UnsupportedFormat);
    }
    let apart = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;

    // An `AudioBufferList` ends in as many buffers as there are, so it is asked
    // how long it will be. u64s, for the alignment.
    const HEADER: usize = size_of::<AudioBufferList>() - size_of::<AudioBuffer>();
    let mut storage = [0_u64; (HEADER + BUFFERS * size_of::<AudioBuffer>()) / 8];
    let mut needed = 0;
    // SAFETY: only the size is asked for, and every other pointer may be null.
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            &mut needed,
            null_mut(),
            0,
            None,
            None,
            0,
            null_mut(),
        )
    };
    if status != 0 || needed < HEADER || needed > size_of_val(&storage) {
        return Err(AudioError::UnsupportedFormat);
    }
    let list = storage.as_mut_ptr().cast::<AudioBufferList>();
    let mut block: *mut CMBlockBuffer = null_mut();
    // SAFETY: `list` has room for the `needed` bytes it was just said to take.
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            null_mut(),
            list,
            needed,
            None,
            None,
            0,
            &mut block,
        )
    };
    let Some(block) = NonNull::new(block).filter(|_| status == 0) else {
        return Err(AudioError::Backend(format!(
            "no samples in a sound buffer (error {status})"
        )));
    };
    // SAFETY: it was handed over retained. Held to the end, because the samples
    // are inside it.
    let _block = unsafe { CFRetained::from_raw(block) };

    // SAFETY: the call above has filled the header in.
    let count = unsafe { (*list).mNumberBuffers } as usize;
    let count = count.min((needed - HEADER) / size_of::<AudioBuffer>());
    // SAFETY: that many buffers follow the header, inside `storage`.
    let buffers =
        unsafe { std::slice::from_raw_parts((&raw const (*list).mBuffers).cast(), count) };
    match buffers {
        [left, right, ..] if apart => interleave(plane(left)?, plane(right)?, ring),
        [both] if !apart && both.mNumberChannels == CHANNELS as u32 => {
            ring.push(plane(both)?);
        }
        [one] if one.mNumberChannels == 1 => {
            let one = plane(one)?;
            interleave(one, one, ring);
        }
        [] => {}
        _ => return Err(AudioError::UnsupportedFormat),
    }
    Ok(())
}

/// The samples of one buffer.
fn plane(buffer: &AudioBuffer) -> Result<&[f32], AudioError> {
    let data = buffer.mData.cast::<f32>();
    let bytes = buffer.mDataByteSize as usize;
    if data.is_null() || bytes == 0 {
        return Ok(&[]);
    }
    if !data.is_aligned() || bytes > 1 << 20 {
        return Err(AudioError::UnsupportedFormat);
    }
    // SAFETY: CoreMedia vouches for the pointer and the length for as long as
    // the block buffer is held, which `queue` does, and any bits are a float.
    Ok(unsafe { std::slice::from_raw_parts(data, bytes / size_of::<f32>()) })
}

fn interleave(left: &[f32], right: &[f32], ring: &Ring) {
    let mut pairs = [0.0; 128 * CHANNELS];
    for (left, right) in left.chunks(128).zip(right.chunks(128)) {
        let frames = left.len().min(right.len());
        let (slots, _) = pairs.as_chunks_mut::<CHANNELS>();
        for (pair, (left, right)) in slots.iter_mut().zip(left.iter().zip(right)) {
            *pair = [*left, *right];
        }
        if !ring.push(&pairs[..frames * CHANNELS]) {
            return;
        }
    }
}

struct Stream {
    stream: Retained<SCStream>,
    listener: Retained<Listener>,
    _queue: DispatchRetained<DispatchQueue>,
}

pub(super) fn open(ring: &Arc<Ring>) -> Result<Box<dyn SoundSource>, AudioError> {
    // Only looked at, never asked for: the picture has done that.
    if !CGPreflightScreenCaptureAccess() {
        return Err(AudioError::PermissionDenied);
    }
    autoreleasepool(|_| {
        let filter = everything()?;
        let config = sound_only();
        let listener = Listener::new(Arc::clone(ring));
        // SAFETY: the filter, the configuration and the delegate are what the
        // initialiser asks for.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*listener)),
            )
        };
        let queue = DispatchQueue::new("dev.remu.sound", None);
        // The picture has nobody to go to otherwise, and the system logs every
        // frame of it that it had to drop.
        for kind in [SCStreamOutputType::Screen, SCStreamOutputType::Audio] {
            // SAFETY: the queue is serial, and the listener may be called on
            // any thread.
            unsafe {
                stream.addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*listener),
                    kind,
                    Some(&queue),
                )
            }
            .map_err(|error| failed(&error))?;
        }
        // From here on dropping it stops it.
        let stream = Stream {
            stream,
            listener,
            _queue: queue,
        };
        let (started, starting) = channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: null, or an error that lives as long as the call.
            let _ = started.send(unsafe { error.as_ref() }.map(failed));
        });
        // SAFETY: the block takes what it is documented to be given.
        unsafe { stream.stream.startCaptureWithCompletionHandler(Some(&done)) };
        match answer(&starting)? {
            None => Ok(Box::new(stream) as Box<dyn SoundSource>),
            Some(why) => Err(why),
        }
    })
}

fn sound_only() -> Retained<SCStreamConfiguration> {
    // SAFETY: a new object and plain values that the documentation allows.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setCapturesAudio(true);
        config.setExcludesCurrentProcessAudio(true);
        config.setSampleRate(SAMPLE_RATE as isize);
        config.setChannelCount(CHANNELS as isize);
        // A stream always has a picture. The smallest, once a second.
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(CMTime {
            value: 1,
            timescale: 1,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        });
        config
    }
}

fn failed(error: &NSError) -> AudioError {
    AudioError::Backend(error.localizedDescription().to_string())
}

fn answer<T>(answers: &Receiver<T>) -> Result<T, AudioError> {
    answers
        .recv_timeout(PATIENCE)
        .map_err(|_| AudioError::Backend("macOS did not answer".into()))
}

/// Something that crosses from the thread the system answers on to this one.
struct Handed<T>(T);

// SAFETY: used for a filter only, which nothing changes once it is made, and
// which the answering thread gives up as it hands it over.
unsafe impl Send for Handed<Retained<SCContentFilter>> {}

/// A filter for one display with every program on it. Sound does not belong to
/// a display, so any will do.
fn everything() -> Result<Retained<SCContentFilter>, AudioError> {
    let (found, finding) = channel();
    let done = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: each is null or lives as long as the call.
            let (content, error) = unsafe { (content.as_ref(), error.as_ref()) };
            let filter = match (content, error) {
                (Some(content), _) => {
                    // SAFETY: reading a list and making a filter of one entry.
                    unsafe { content.displays() }
                        .firstObject()
                        .map(|display| unsafe {
                            SCContentFilter::initWithDisplay_excludingWindows(
                                SCContentFilter::alloc(),
                                &display,
                                &NSArray::new(),
                            )
                        })
                        .map(Handed)
                        .ok_or_else(|| AudioError::Backend("there is no display".into()))
                }
                (None, Some(error)) => Err(failed(error)),
                (None, None) => Err(AudioError::Backend("macOS listed nothing".into())),
            };
            let _ = found.send(filter);
        },
    );
    // SAFETY: the block takes what it is documented to be given.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    Ok(answer(&finding)??.0)
}

impl SoundSource for Stream {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn check(&mut self) -> Result<(), AudioError> {
        let stopped = &self.listener.ivars().stopped;
        match stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Stopping takes a moment and nobody waits for it, so what the stream
        // still calls is kept until it says that it is done.
        let kept = (self.stream.clone(), self.listener.clone());
        let done = RcBlock::new(move |_: *mut NSError| {
            let _ = &kept;
        });
        // SAFETY: the block takes what it is documented to be given.
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&done)) };
    }
}

/// None of these capture anything or need a permission: they check what this
/// module makes of the buffers the system hands over against buffers made here.
#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_audio_types::AudioStreamBasicDescription;
    use objc2_core_media::{kCMTimeInvalid, CMAudioFormatDescriptionCreate, CMSampleTimingInfo};

    #[repr(C)]
    struct Two {
        count: u32,
        buffers: [AudioBuffer; 2],
    }

    /// A sample buffer like ScreenCaptureKit's: `planes` of floats, each holding
    /// `channels` interleaved.
    fn sample(rate: f64, channels: u32, planes: &mut [Vec<f32>]) -> CFRetained<CMSampleBuffer> {
        let apart = planes.len() > 1;
        let frames = planes[0].len() / channels as usize;
        let bytes = channels * 4;
        let mut format = AudioStreamBasicDescription {
            mSampleRate: rate,
            mFormatID: kAudioFormatLinearPCM,
            // Packed, as well as float.
            mFormatFlags: kAudioFormatFlagIsFloat
                | 1 << 3
                | if apart {
                    kAudioFormatFlagIsNonInterleaved
                } else {
                    0
                },
            mBytesPerPacket: bytes,
            mFramesPerPacket: 1,
            mBytesPerFrame: bytes,
            mChannelsPerFrame: channels * planes.len() as u32,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let buffer = |plane: Option<&mut Vec<f32>>| AudioBuffer {
            mNumberChannels: channels,
            mDataByteSize: plane.as_ref().map_or(0, |plane| plane.len() as u32 * 4),
            mData: plane.map_or(null_mut(), |plane| plane.as_mut_ptr().cast()),
        };
        let count = planes.len() as u32;
        let mut planes = planes.iter_mut();
        let mut list = Two {
            count,
            buffers: [buffer(planes.next()), buffer(planes.next())],
        };
        let mut description = std::ptr::null();
        let mut out: *mut CMSampleBuffer = null_mut();
        // SAFETY: everything passed is alive and of the sizes given, and the two
        // objects made are checked before they are used.
        unsafe {
            let status = CMAudioFormatDescriptionCreate(
                None,
                NonNull::from(&mut format),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                None,
                NonNull::from(&mut description),
            );
            assert_eq!(status, 0);
            let description =
                CFRetained::from_raw(NonNull::new(description.cast_mut()).expect("a format"));
            let timing = CMSampleTimingInfo {
                duration: CMTime {
                    value: 1,
                    timescale: rate as i32,
                    flags: CMTimeFlags::Valid,
                    epoch: 0,
                },
                presentationTimeStamp: CMTime {
                    value: 0,
                    timescale: 1,
                    flags: CMTimeFlags::Valid,
                    epoch: 0,
                },
                decodeTimeStamp: kCMTimeInvalid,
            };
            let status = CMSampleBuffer::create(
                None,
                None,
                false,
                None,
                null_mut(),
                Some(&description),
                frames as isize,
                1,
                &timing,
                0,
                std::ptr::null(),
                NonNull::from(&mut out),
            );
            assert_eq!(status, 0);
            let sample = CFRetained::from_raw(NonNull::new(out).expect("a buffer"));
            let status = sample.set_data_buffer_from_audio_buffer_list(
                None,
                None,
                0,
                NonNull::from(&mut list).cast(),
            );
            assert_eq!(status, 0);
            sample
        }
    }

    fn queued(sample: &CMSampleBuffer) -> Result<Vec<f32>, AudioError> {
        let ring = Ring::new(4096);
        queue(sample, &ring)?;
        let mut out = vec![0.0; ring.len()];
        ring.pop(&mut out);
        Ok(out)
    }

    const RATE: f64 = SAMPLE_RATE as f64;

    #[test]
    fn a_buffer_for_each_side_is_what_the_system_sends_and_comes_out_as_pairs() {
        let left: Vec<f32> = (0..960).map(|n| n as f32).collect();
        let right: Vec<f32> = left.iter().map(|n| -n).collect();
        let out = queued(&sample(RATE, 1, &mut [left, right])).unwrap();
        assert_eq!(out.len(), 1920);
        for (n, pair) in out.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(*pair, [n as f32, -(n as f32)]);
        }
    }

    #[test]
    fn one_buffer_with_both_sides_or_with_one_is_taken_too() {
        let both: Vec<f32> = (0..960).map(|n| n as f32).collect();
        assert_eq!(queued(&sample(RATE, 2, &mut [both.clone()])).unwrap(), both);
        let one = queued(&sample(RATE, 1, &mut [vec![0.5, 0.25]])).unwrap();
        assert_eq!(one, [0.5, 0.5, 0.25, 0.25]);
    }

    #[test]
    fn a_format_nobody_asked_for_is_an_error_and_not_noise() {
        let wrong = sample(44_100.0, 1, &mut [vec![0.0; 960], vec![0.0; 960]]);
        assert_eq!(queued(&wrong), Err(AudioError::UnsupportedFormat));
    }

    #[test]
    fn the_stream_is_set_up_for_sound_without_remus_own() {
        let config = sound_only();
        // SAFETY: reading back plain values.
        unsafe {
            assert!(config.capturesAudio());
            assert!(config.excludesCurrentProcessAudio());
            assert_eq!(config.sampleRate(), 48_000);
            assert_eq!(config.channelCount(), 2);
        }
    }

    #[test]
    fn a_stream_that_stopped_keeps_the_first_reason_it_was_given() {
        // Making one registers the class, which checks its methods against the
        // system's protocols.
        let listener = Listener::new(Arc::new(Ring::new(16)));
        assert!(listener.ivars().stopped.lock().unwrap().is_none());
        listener.ivars().stop(AudioError::UnsupportedFormat);
        listener.ivars().stop(AudioError::NoDevice);
        let stopped = listener.ivars().stopped.lock().unwrap().clone();
        assert_eq!(stopped, Some(AudioError::UnsupportedFormat));
    }
}

//! Media Foundation hardware transforms with their asynchronous event contract.

use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{Interface, PWSTR};

use super::{CodecError, Output, Result, mf, process_output};

pub(super) struct Candidate {
    pub transform: IMFTransform,
    pub activation: Activation,
    pub name: String,
}

pub(super) struct Activation(IMFActivate);

impl Drop for Activation {
    fn drop(&mut self) {
        // SAFETY: shut down this hardware activation, including a candidate
        // whose format negotiation failed before a codec could be returned.
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

pub(super) fn candidates(encoder: bool) -> Vec<Candidate> {
    let category = if encoder {
        MFT_CATEGORY_VIDEO_ENCODER
    } else {
        MFT_CATEGORY_VIDEO_DECODER
    };
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: if encoder {
            MFVideoFormat_NV12
        } else {
            MFVideoFormat_H264
        },
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: if encoder {
            MFVideoFormat_H264
        } else {
            MFVideoFormat_NV12
        },
    };
    let mut array = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: type descriptors and out pointers live for the call. Windows
    // allocates an array of owned COM references using CoTaskMemAlloc.
    let enumerated = unsafe {
        MFTEnumEx(
            category,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut array,
            &mut count,
        )
    };
    if enumerated.is_err() || array.is_null() {
        return Vec::new();
    }
    // SAFETY: the successful enumeration reports exactly count entries.
    let activations = unsafe { std::slice::from_raw_parts_mut(array, count as usize) };
    let mut result = Vec::new();
    for activation in activations.iter_mut().filter_map(Option::take) {
        // SAFETY: plain COM activation on a live enumeration object.
        if let Ok(transform) = unsafe { activation.ActivateObject::<IMFTransform>() } {
            let name = friendly_name(&activation).unwrap_or_else(|| {
                format!(
                    "hardware H.264 {}",
                    if encoder { "encoder" } else { "decoder" }
                )
            });
            result.push(Candidate {
                transform,
                activation: Activation(activation),
                name,
            });
        }
    }
    // SAFETY: all COM references have been taken out; free only the array.
    unsafe {
        CoTaskMemFree(Some(array.cast()));
    }
    result
}

fn friendly_name(activation: &IMFActivate) -> Option<String> {
    let mut name = PWSTR::null();
    let mut length = 0;
    // SAFETY: out pointers live and Windows allocates the returned UTF-16.
    unsafe {
        activation
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut length)
            .ok()?;
    }
    if name.is_null() {
        return None;
    }
    // SAFETY: GetAllocatedString reports length UTF-16 units, excluding NUL.
    let text =
        unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(name.0, length as usize)) };
    // SAFETY: this string was allocated by the COM task allocator.
    unsafe {
        CoTaskMemFree(Some(name.0.cast()));
    }
    Some(text)
}

pub(super) struct AsyncTransform {
    events: IMFMediaEventGenerator,
    input_ready: u32,
    output_ready: u32,
}

impl AsyncTransform {
    pub fn unlock(transform: &IMFTransform) -> Result<Option<Self>> {
        // SAFETY: plain COM calls on a transform created on this thread.
        unsafe {
            let attributes = transform
                .GetAttributes()
                .map_err(mf("hardware attributes"))?;
            if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                return Ok(None);
            }
            attributes
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(mf("unlock asynchronous hardware codec"))?;
            let events = transform.cast().map_err(mf("hardware codec events"))?;
            Ok(Some(Self {
                events,
                input_ready: 0,
                output_ready: 0,
            }))
        }
    }

    fn poll(&mut self) -> Result<()> {
        loop {
            // SAFETY: nonblocking event read on this transform's generator.
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(error) => return Err(mf("hardware codec GetEvent")(error)),
            };
            // SAFETY: the returned event is a live COM object.
            unsafe {
                event
                    .GetStatus()
                    .map_err(mf("hardware codec event status"))?
                    .ok()
                    .map_err(mf("hardware codec asynchronous failure"))?;
            }
            // SAFETY: the returned event is a live COM object.
            match unsafe { event.GetType() }.map_err(mf("hardware codec event type"))? {
                value if value == METransformNeedInput.0 as u32 => self.input_ready += 1,
                value if value == METransformHaveOutput.0 as u32 => self.output_ready += 1,
                _ => {}
            }
        }
    }

    pub fn submit(
        &mut self,
        transform: &IMFTransform,
        sample: &IMFSample,
        output: &mut Vec<Output>,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            self.poll()?;
            self.drain(transform, output)?;
            if self.input_ready != 0 {
                break;
            }
            if Instant::now() >= deadline {
                return Err(CodecError::Unavailable(
                    "hardware codec timed out waiting for input".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: one METransformNeedInput grants one input sample.
        unsafe { transform.ProcessInput(0, sample, 0) }
            .map_err(mf("hardware codec ProcessInput"))?;
        self.input_ready -= 1;
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            self.poll()?;
            self.drain(transform, output)?;
            if !output.is_empty() || self.input_ready != 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(CodecError::Unavailable(
                    "hardware codec timed out waiting for output".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn drain(&mut self, transform: &IMFTransform, output: &mut Vec<Output>) -> Result<()> {
        while self.output_ready != 0 {
            self.output_ready -= 1;
            let value = process_output(transform)?;
            if matches!(value, Output::NeedMoreInput) {
                continue;
            }
            output.push(value);
        }
        Ok(())
    }
}

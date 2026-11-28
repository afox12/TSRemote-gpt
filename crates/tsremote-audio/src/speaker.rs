//! Temporary endpoint mute. The remote WASAPI loopback stream remains open.
//! COM endpoint objects stay on their creating desktop capture thread.

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::core::GUID;

use crate::{Result, enumerator, win};

const CONTEXT: GUID = GUID::from_u128(0xf65fbc5d_934b_4689_a0ed_86488ddfa7e0);

trait Endpoint {
    fn muted(&self) -> Result<bool>;
    fn set_muted(&self, muted: bool) -> Result<()>;
}

impl Endpoint for IAudioEndpointVolume {
    fn muted(&self) -> Result<bool> {
        // SAFETY: this apartment-owned interface remains alive for the call.
        unsafe { self.GetMute() }
            .map(|value| value.as_bool())
            .map_err(win("IAudioEndpointVolume::GetMute"))
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        // SAFETY: the context GUID is static and the endpoint lives on this thread.
        unsafe { self.SetMute(muted, &CONTEXT) }.map_err(win("IAudioEndpointVolume::SetMute"))
    }
}

fn endpoint() -> Result<IAudioEndpointVolume> {
    // SAFETY: COM is initialized by enumerator and objects remain on this thread.
    unsafe {
        enumerator()?
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(win("GetDefaultAudioEndpoint"))?
            .Activate(CLSCTX_ALL, None)
            .map_err(win("Activate(IAudioEndpointVolume)"))
    }
}

/// Reads actual mute of the current default speaker endpoint.
pub fn speakers_muted() -> Result<bool> {
    endpoint()?.muted()
}

struct Lease<E: Endpoint> {
    endpoint: E,
    original: bool,
    active: bool,
}

impl<E: Endpoint> Lease<E> {
    fn acquire(endpoint: E) -> Result<Self> {
        let original = endpoint.muted()?;
        let lease = Self {
            endpoint,
            original,
            active: true,
        };
        // If a device returns an error after changing state, Drop still has
        // the original mute value and can attempt restoration.
        lease.endpoint.set_muted(true)?;
        Ok(lease)
    }

    fn restore(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        // A local unmute takes precedence. Never undo the user's later choice.
        if self.endpoint.muted()? {
            self.endpoint.set_muted(self.original)?;
        }
        self.active = false;
        Ok(())
    }
}

impl<E: Endpoint> Drop for Lease<E> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Mutes only the speaker endpoint, preserving its original mute state.
/// Explicit disable and Drop restore that same endpoint, even if the default
/// output changed while the remote view was active.
pub struct SpeakerMuteLease(Lease<IAudioEndpointVolume>);

impl SpeakerMuteLease {
    pub fn acquire() -> Result<Self> {
        Ok(Self(Lease::acquire(endpoint()?)?))
    }
    pub fn restore(&mut self) -> Result<()> {
        self.0.restore()
    }
    pub fn is_active(&self) -> bool {
        self.0.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Fake(Rc<Cell<bool>>, Rc<Cell<u32>>);
    impl Endpoint for Fake {
        fn muted(&self) -> Result<bool> {
            Ok(self.0.get())
        }
        fn set_muted(&self, muted: bool) -> Result<()> {
            self.0.set(muted);
            self.1.set(self.1.get() + 1);
            Ok(())
        }
    }
    fn fake(muted: bool) -> Fake {
        Fake(Rc::new(Cell::new(muted)), Rc::new(Cell::new(0)))
    }

    #[test]
    fn mute_is_restored_on_drop_and_on_explicit_disable_only_once() {
        let output = fake(false);
        let mut lease = Lease::acquire(output.clone()).unwrap();
        assert!(output.0.get());
        lease.restore().unwrap();
        assert!(!output.0.get());
        drop(lease);
        assert_eq!(output.1.get(), 2);
        {
            let _lease = Lease::acquire(output.clone()).unwrap();
            assert!(output.0.get());
        }
        assert!(!output.0.get());
    }

    #[test]
    fn original_mute_and_later_local_unmute_are_preserved() {
        let originally_muted = fake(true);
        drop(Lease::acquire(originally_muted.clone()).unwrap());
        assert!(originally_muted.0.get());
        let output = fake(false);
        let lease = Lease::acquire(output.clone()).unwrap();
        output.0.set(false);
        drop(lease);
        assert!(!output.0.get());
        assert_eq!(output.1.get(), 1);
    }

    #[test]
    fn partial_device_failure_still_restores_the_original_mute() {
        struct Failing(Fake, Cell<bool>);
        impl Endpoint for Failing {
            fn muted(&self) -> Result<bool> {
                self.0.muted()
            }
            fn set_muted(&self, muted: bool) -> Result<()> {
                self.0.set_muted(muted)?;
                if self.1.replace(false) {
                    Err(crate::AudioError::Unavailable(
                        "simulated endpoint failure".into(),
                    ))
                } else {
                    Ok(())
                }
            }
        }
        let output = fake(false);
        assert!(Lease::acquire(Failing(output.clone(), Cell::new(true))).is_err());
        assert!(!output.0.get());
        assert_eq!(output.1.get(), 2);
    }
}

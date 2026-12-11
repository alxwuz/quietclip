//! Hardware encoders. v1 ships NVENC only; AMF/QSV implement the same trait later.

pub mod nvenc;
mod nvenc_sys;

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// Receives each encoded access unit: Annex-B bytes, pts (100 ns QPC units), keyframe flag.
/// Called on the encoder's output thread; the slice is only valid during the call.
pub type Sink = Box<dyn FnMut(&[u8], i64, bool) + Send>;

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub size: (u32, u32),
    pub fps: u32,
    pub bitrate_kbps: u32,
}

pub trait Encoder: Send {
    fn name(&self) -> &'static str;
    /// NV12 textures the converter renders into; indexed by slot.
    fn input_textures(&self) -> &[ID3D11Texture2D];
    /// A free input slot, or None if the encoder is still busy with all of them.
    fn acquire(&mut self) -> Option<usize>;
    /// Return a slot that was acquired but won't be submitted.
    fn release(&mut self, slot: usize);
    /// Deliver any finished packets to the sink without waiting.
    fn poll(&mut self);
    /// Encode the texture in `slot`. Takes ownership of the slot until its packet is out.
    fn submit(&mut self, slot: usize, pts: i64, force_idr: bool) -> Result<(), String>;
}

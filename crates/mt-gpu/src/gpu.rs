//! Device, queue, and shader library acquisition.
//!
//! Every failure here is fatal-at-startup and reported as a typed error, never a
//! panic: `mt-shell` turns these into an `NSAlert` (spec §6).

use std::fmt;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSString, NSURL};
use objc2_metal::{
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLPixelFormat,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState,
};

/// Pixel format of the window drawable on the fast path.
///
/// `_srgb`, deliberately, against RENDERER §5.1 — see spec §9.6. The fast path renders
/// glyphs straight into the drawable, so the hardware has to linearize for blending and
/// re-encode on write. The manual encode stays in the composite pass, which targets a
/// linear `rgba16Float` intermediate instead.
pub const DRAWABLE_FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm_sRGB;

#[derive(Debug)]
pub enum GpuError {
    NoDevice,
    NoQueue,
    MetallibMissing(PathBuf),
    LibraryLoad(String),
    FunctionMissing(&'static str),
    PipelineCreate(&'static str, String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice => write!(f, "no Metal device available"),
            Self::NoQueue => write!(f, "could not create a Metal command queue"),
            Self::MetallibMissing(p) => write!(f, "shader library not found at {}", p.display()),
            Self::LibraryLoad(e) => write!(f, "could not load the shader library: {e}"),
            Self::FunctionMissing(n) => write!(f, "shader function `{n}` missing from the library"),
            Self::PipelineCreate(n, e) => write!(f, "could not create pipeline `{n}`: {e}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// Resolves the `.metallib`, preferring a bundled copy so a shipped `.app` never
/// depends on a build-time path.
pub fn metallib_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        // <App>.app/Contents/MacOS/<exe> → <App>.app/Contents/Resources/default.metallib
        if let Some(resources) = exe.parent().and_then(|p| p.parent()) {
            let bundled = resources.join("Resources/default.metallib");
            if bundled.is_file() {
                return bundled;
            }
        }
    }
    PathBuf::from(env!("MT_METALLIB"))
}

pub struct Gpu {
    pub device: Retained<ProtocolObject<dyn MTLDevice>>,
    pub queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pub library: Retained<ProtocolObject<dyn MTLLibrary>>,
}

impl Gpu {
    pub fn new() -> Result<Self, GpuError> {
        let device = MTLCreateSystemDefaultDevice().ok_or(GpuError::NoDevice)?;
        let queue = device.newCommandQueue().ok_or(GpuError::NoQueue)?;

        let path = metallib_path();
        if !path.is_file() {
            return Err(GpuError::MetallibMissing(path));
        }
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let library = device
            .newLibraryWithURL_error(&url)
            .map_err(|e| GpuError::LibraryLoad(e.localizedDescription().to_string()))?;

        Ok(Self {
            device,
            queue,
            library,
        })
    }

    /// Builds a render pipeline from a vertex/fragment pair, with premultiplied-alpha
    /// blending as specified in RENDERER §5.5.
    pub fn pipeline(
        &self,
        label: &'static str,
        vertex: &'static str,
        fragment: &'static str,
        format: MTLPixelFormat,
        blending: bool,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, GpuError> {
        let vfn = self
            .library
            .newFunctionWithName(&NSString::from_str(vertex))
            .ok_or(GpuError::FunctionMissing(vertex))?;
        let ffn = self
            .library
            .newFunctionWithName(&NSString::from_str(fragment))
            .ok_or(GpuError::FunctionMissing(fragment))?;

        let desc = MTLRenderPipelineDescriptor::new();
        desc.setLabel(Some(&NSString::from_str(label)));
        desc.setVertexFunction(Some(&vfn));
        desc.setFragmentFunction(Some(&ffn));

        let att = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
        att.setPixelFormat(format);
        if blending {
            use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
            att.setBlendingEnabled(true);
            att.setRgbBlendOperation(MTLBlendOperation::Add);
            att.setAlphaBlendOperation(MTLBlendOperation::Add);
            att.setSourceRGBBlendFactor(MTLBlendFactor::One);
            att.setSourceAlphaBlendFactor(MTLBlendFactor::One);
            att.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
            att.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        }

        self.device
            .newRenderPipelineStateWithDescriptor_error(&desc)
            .map_err(|e| GpuError::PipelineCreate(label, e.localizedDescription().to_string()))
    }
}

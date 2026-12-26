//! Media Foundation: the sounds, the videos and the camera. Some editions of Windows come without it, and Vigil must start on those
//! too, so nothing here is linked to: each function is looked up when it's first used.

use std::ffi::c_void;
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Foundation::{E_FAIL, ERROR_MOD_NOT_FOUND, FreeLibrary};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFByteStream, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader,
    MF_BYTESTREAM_CONTENT_TYPE, MF_PD_DURATION, MF_SOURCE_READER_MEDIASOURCE, MF_VERSION, MFSTARTUP_LITE,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{Error, GUID, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result, w};

macro_rules! functions {
    ($($library:literal: $name:ident($($argument:ident: $type:ty),*);)+) => {
        /// The functions, as Windows has them.
        #[allow(non_snake_case)]
        mod raw {
            use super::*;
            $(pub(super) unsafe fn $name($($argument: $type),*) -> Result<()> {
                static ADDRESS: OnceLock<usize> = OnceLock::new();
                let address = *ADDRESS.get_or_init(|| find($library, concat!(stringify!($name), "\0")));
                if address == 0 {
                    return Err(ERROR_MOD_NOT_FOUND.to_hresult().into());
                }
                let call: unsafe extern "system" fn($($type),*) -> HRESULT = unsafe { std::mem::transmute(address) };
                unsafe { call($($argument),*) }.ok()
            })+
        }
    };
}

functions! {
    "mfplat.dll": MFStartup(version: u32, flags: u32);
    "mfplat.dll": MFCreateAttributes(made: *mut Option<IMFAttributes>, size: u32);
    "mfplat.dll": MFCreateMediaType(made: *mut Option<IMFMediaType>);
    "mfplat.dll": MFCreateSample(made: *mut Option<IMFSample>);
    "mfplat.dll": MFCreateMemoryBuffer(size: u32, made: *mut Option<IMFMediaBuffer>);
    "mfplat.dll": MFCreateMFByteStreamOnStream(stream: *mut c_void, made: *mut Option<IMFByteStream>);
    "mf.dll": MFEnumDeviceSources(attributes: *mut c_void, found: *mut *mut Option<IMFActivate>, count: *mut u32);
    "mfreadwrite.dll": MFCreateSourceReaderFromByteStream(stream: *mut c_void, attributes: *mut c_void, made: *mut Option<IMFSourceReader>);
    "mfreadwrite.dll": MFCreateSourceReaderFromURL(url: PCWSTR, attributes: *mut c_void, made: *mut Option<IMFSourceReader>);
    "mfreadwrite.dll": MFCreateSourceReaderFromMediaSource(source: *mut c_void, attributes: *mut c_void, made: *mut Option<IMFSourceReader>);
    "mfreadwrite.dll": MFCreateSinkWriterFromURL(url: PCWSTR, stream: *mut c_void, attributes: *mut c_void, made: *mut Option<IMFSinkWriter>);
}

fn find(library: &str, name: &str) -> usize {
    unsafe {
        let Ok(module) = LoadLibraryExW(&HSTRING::from(library), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return 0 };
        match GetProcAddress(module, PCSTR(name.as_ptr())) {
            // The library stays: something in it is about to be used.
            Some(function) => function as usize,
            None => {
                let _ = FreeLibrary(module);
                0
            }
        }
    }
}

/// What a function that fills in an object made, or its error.
fn made<T>(make: impl FnOnce(*mut Option<T>) -> Result<()>) -> Result<T> {
    let mut object = None;
    make(&mut object)?;
    object.ok_or_else(|| E_FAIL.into())
}

fn raw_of<T: Interface>(object: Option<&T>) -> *mut c_void {
    object.map_or(std::ptr::null_mut(), Interface::as_raw)
}

/// COM for this thread, for as long as it lives.
pub(crate) struct Com {
    started: bool,
    /// It can't go to another thread.
    _here: std::marker::PhantomData<*const ()>,
}

impl Com {
    pub(crate) fn start() -> Self {
        Self { started: unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok(), _here: std::marker::PhantomData }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.started {
            unsafe { CoUninitialize() };
        }
    }
}

/// Media Foundation, on this thread.
pub(crate) struct Media(#[allow(dead_code)] Com);

impl Media {
    pub(crate) fn start() -> Result<Self> {
        static STARTED: OnceLock<std::result::Result<(), HRESULT>> = OnceLock::new();
        let me = Self(Com::start());
        // Once for the whole process, until it ends.
        (*STARTED.get_or_init(|| unsafe { raw::MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|error| error.code())))
            .map_err(Error::from)?;
        Ok(me)
    }

    pub(crate) fn attributes(&self) -> Result<IMFAttributes> {
        made(|object| unsafe { raw::MFCreateAttributes(object, 4) })
    }

    pub(crate) fn media_type(&self) -> Result<IMFMediaType> {
        made(|object| unsafe { raw::MFCreateMediaType(object) })
    }

    pub(crate) fn sample(&self, buffer: &IMFMediaBuffer) -> Result<IMFSample> {
        let sample: IMFSample = made(|object| unsafe { raw::MFCreateSample(object) })?;
        unsafe { sample.AddBuffer(buffer) }?;
        Ok(sample)
    }

    pub(crate) fn buffer(&self, size: u32) -> Result<IMFMediaBuffer> {
        made(|object| unsafe { raw::MFCreateMemoryBuffer(size, object) })
    }

    /// Reads an MP3 that's in memory.
    pub(crate) fn read_mp3(&self, bytes: &[u8]) -> Result<IMFSourceReader> {
        let memory = unsafe { SHCreateMemStream(Some(bytes)) }.ok_or(E_FAIL)?;
        let stream: IMFByteStream = made(|object| unsafe { raw::MFCreateMFByteStreamOnStream(memory.as_raw(), object) })?;
        unsafe { stream.cast::<IMFAttributes>()?.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("audio/mpeg")) }?;
        made(|object| unsafe { raw::MFCreateSourceReaderFromByteStream(stream.as_raw(), std::ptr::null_mut(), object) })
    }

    pub(crate) fn read_file(&self, file: &Path, attributes: Option<&IMFAttributes>) -> Result<IMFSourceReader> {
        let file = HSTRING::from(file);
        made(|object| unsafe { raw::MFCreateSourceReaderFromURL(PCWSTR(file.as_ptr()), raw_of(attributes), object) })
    }

    pub(crate) fn read_source(
        &self,
        source: &windows::Win32::Media::MediaFoundation::IMFMediaSource,
        attributes: Option<&IMFAttributes>,
    ) -> Result<IMFSourceReader> {
        made(|object| unsafe { raw::MFCreateSourceReaderFromMediaSource(source.as_raw(), raw_of(attributes), object) })
    }

    pub(crate) fn write_file(&self, file: &Path, attributes: Option<&IMFAttributes>) -> Result<IMFSinkWriter> {
        let file = HSTRING::from(file);
        made(|object| unsafe { raw::MFCreateSinkWriterFromURL(PCWSTR(file.as_ptr()), std::ptr::null_mut(), raw_of(attributes), object) })
    }

    /// The devices these attributes ask for.
    pub(crate) fn devices(&self, attributes: &IMFAttributes) -> Result<Vec<IMFActivate>> {
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        unsafe {
            raw::MFEnumDeviceSources(attributes.as_raw(), &mut list, &mut count)?;
            let found = (0..count as usize).filter_map(|index| list.add(index).read()).collect();
            windows::Win32::System::Com::CoTaskMemFree(Some(list.cast()));
            Ok(found)
        }
    }
}

/// How long it is, in seconds, if it says.
pub(crate) fn length(reader: &IMFSourceReader) -> Option<f64> {
    let value = unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) }.ok()?;
    u64::try_from(&value).ok().map(|ticks| ticks as f64 / 1e7)
}

/// Back to the beginning.
pub(crate) fn rewind(reader: &IMFSourceReader) -> Result<()> {
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &0i64.into()) }
}

/// What's in a sample's buffer.
pub(crate) fn with_bytes<T>(buffer: &IMFMediaBuffer, look: impl FnOnce(&mut [u8]) -> T) -> Result<T> {
    let (mut data, mut most, mut length) = (std::ptr::null_mut(), 0, 0);
    unsafe {
        buffer.Lock(&mut data, Some(&mut most), Some(&mut length))?;
        let result = look(if data.is_null() { &mut [] } else { std::slice::from_raw_parts_mut(data, length as usize) });
        buffer.Unlock()?;
        Ok(result)
    }
}

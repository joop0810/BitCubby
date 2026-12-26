//! System-DLLs für Grafik, Video und Ton werden erst zur Laufzeit und **nur aus System32**
//! geladen – nicht über die Importtabelle. Sonst würde Windows sie beim Start schon laden,
//! bevor die Härtung greift, und dabei zuerst im Ordner der EXE suchen („DLL-Planting“).

use std::ffi::{c_void, CStr};

use windows::core::{Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIFactory1};
use windows::Win32::Media::Audio::{IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

use crate::util::wide;

type R<T> = windows::core::Result<T>;

fn get(dll: &str, name: &CStr) -> R<usize> {
    unsafe {
        let w = wide(dll);
        let lib: HMODULE = LoadLibraryExW(PCWSTR(w.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        GetProcAddress(lib, windows::core::PCSTR(name.as_ptr().cast()))
            .map(|f| f as usize)
            .ok_or_else(|| windows::core::Error::new(E_FAIL, format!("{dll}: {} fehlt", name.to_string_lossy())))
    }
}

/// Aus einem rohen Zeiger (mit eigener Referenz) ein Interface machen
unsafe fn take<T: Interface>(p: *mut c_void) -> R<T> {
    if p.is_null() {
        Err(windows::core::Error::new(E_FAIL, "leerer Zeiger"))
    } else {
        Ok(T::from_raw(p))
    }
}

macro_rules! f {
    ($dll:literal, $name:literal, fn($($t:ty),*)) => {{
        let a = get($dll, $name)?;
        std::mem::transmute::<usize, unsafe extern "system" fn($($t),*) -> HRESULT>(a)
    }};
}

pub fn mf_startup() -> R<()> {
    unsafe {
        let f = f!("mfplat.dll", c"MFStartup", fn(u32, u32));
        f(MF_VERSION, MFSTARTUP_LITE).ok()
    }
}

pub fn mf_shutdown() {
    unsafe {
        if let Ok(a) = get("mfplat.dll", c"MFShutdown") {
            let f = std::mem::transmute::<usize, unsafe extern "system" fn() -> HRESULT>(a);
            let _ = f();
        }
    }
}

pub fn media_type() -> R<IMFMediaType> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateMediaType", fn(*mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        take(p)
    }
}

pub fn attributes(n: u32) -> R<IMFAttributes> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateAttributes", fn(*mut *mut c_void, u32));
        let mut p = std::ptr::null_mut();
        f(&mut p, n).ok()?;
        take(p)
    }
}

pub fn sample() -> R<IMFSample> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateSample", fn(*mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        take(p)
    }
}

pub fn memory_buffer(len: u32) -> R<IMFMediaBuffer> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateMemoryBuffer", fn(u32, *mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(len, &mut p).ok()?;
        take(p)
    }
}

pub fn dxgi_device_manager() -> R<(u32, IMFDXGIDeviceManager)> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateDXGIDeviceManager", fn(*mut u32, *mut *mut c_void));
        let (mut token, mut p) = (0u32, std::ptr::null_mut());
        f(&mut token, &mut p).ok()?;
        Ok((token, take(p)?))
    }
}

pub fn dxgi_surface_buffer(tex: &impl Interface) -> R<IMFMediaBuffer> {
    unsafe {
        let f = f!("mfplat.dll", c"MFCreateDXGISurfaceBuffer", fn(*const GUID, *mut c_void, u32, i32, *mut *mut c_void));
        let iid = windows::Win32::Graphics::Direct3D11::ID3D11Texture2D::IID;
        let mut p = std::ptr::null_mut();
        f(&iid, tex.as_raw(), 0, 0, &mut p).ok()?;
        take(p)
    }
}

/// Encoder suchen; liefert die Aktivierungsobjekte (das erste ist das beste)
pub fn enum_encoders(category: GUID, flags: u32, out: &MFT_REGISTER_TYPE_INFO, attrs: Option<&IMFAttributes>) -> R<Vec<IMFActivate>> {
    unsafe {
        let mut list: *mut *mut c_void = std::ptr::null_mut();
        let mut n = 0u32;
        let hr = match attrs {
            Some(a) => {
                let f = f!("mfplat.dll", c"MFTEnum2", fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut c_void, *mut *mut *mut c_void, *mut u32));
                f(category, flags, std::ptr::null(), out, a.as_raw(), &mut list, &mut n)
            }
            None => {
                let f = f!("mfplat.dll", c"MFTEnumEx", fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut *mut *mut c_void, *mut u32));
                f(category, flags, std::ptr::null(), out, &mut list, &mut n)
            }
        };
        let mut v = Vec::new();
        if !list.is_null() {
            for i in 0..n as usize {
                let p = *list.add(i);
                if !p.is_null() {
                    v.push(IMFActivate::from_raw(p));
                }
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const c_void));
        }
        hr.ok()?;
        Ok(v)
    }
}

pub fn sink_writer(path: &[u16], attrs: &IMFAttributes) -> R<IMFSinkWriter> {
    unsafe {
        let f = f!("mfreadwrite.dll", c"MFCreateSinkWriterFromURL", fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(PCWSTR(path.as_ptr()), std::ptr::null_mut(), attrs.as_raw(), &mut p).ok()?;
        take(p)
    }
}

pub fn source_reader(path: &[u16], attrs: &IMFAttributes) -> R<IMFSourceReader> {
    unsafe {
        let f = f!("mfreadwrite.dll", c"MFCreateSourceReaderFromURL", fn(PCWSTR, *mut c_void, *mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(PCWSTR(path.as_ptr()), attrs.as_raw(), &mut p).ok()?;
        take(p)
    }
}

pub fn dxgi_factory() -> R<IDXGIFactory1> {
    unsafe {
        let f = f!("dxgi.dll", c"CreateDXGIFactory1", fn(*const GUID, *mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(&IDXGIFactory1::IID, &mut p).ok()?;
        take(p)
    }
}

pub fn d3d11_device(adapter: &IDXGIAdapter, flags: D3D11_CREATE_DEVICE_FLAG, levels: &[D3D_FEATURE_LEVEL]) -> R<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let f = f!(
            "d3d11.dll",
            c"D3D11CreateDevice",
            fn(*mut c_void, i32, *mut c_void, u32, *const D3D_FEATURE_LEVEL, u32, u32, *mut *mut c_void, *mut D3D_FEATURE_LEVEL, *mut *mut c_void)
        );
        let (mut d, mut c) = (std::ptr::null_mut(), std::ptr::null_mut());
        // D3D_DRIVER_TYPE_UNKNOWN = 0 (Pflicht, wenn ein Adapter angegeben ist)
        f(adapter.as_raw(), 0, std::ptr::null_mut(), flags.0, levels.as_ptr(), levels.len() as u32, D3D11_SDK_VERSION, &mut d, std::ptr::null_mut(), &mut c).ok()?;
        Ok((take(d)?, take(c)?))
    }
}

pub fn activate_audio(path: PCWSTR, iid: &GUID, params: *const PROPVARIANT, handler: &IActivateAudioInterfaceCompletionHandler) -> R<IActivateAudioInterfaceAsyncOperation> {
    unsafe {
        let f = f!("mmdevapi.dll", c"ActivateAudioInterfaceAsync", fn(PCWSTR, *const GUID, *const PROPVARIANT, *mut c_void, *mut *mut c_void));
        let mut p = std::ptr::null_mut();
        f(path, iid, params, handler.as_raw(), &mut p).ok()?;
        take(p)
    }
}

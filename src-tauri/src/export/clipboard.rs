use std::{ffi::OsStr, mem::size_of, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    System::{DataExchange::*, Memory::*},
};

const CF_HDROP: u32 = 15;

#[repr(C)]
struct DropFiles {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

fn build_hdrop_bytes(path: &Path) -> Vec<u8> {
    let header = DropFiles {
        p_files: size_of::<DropFiles>() as u32,
        pt_x: 0,
        pt_y: 0,
        f_nc: 0,
        f_wide: 1,
    };
    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain([0, 0]).collect();
    let mut buf = Vec::with_capacity(size_of::<DropFiles>() + wide.len() * 2);
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const DropFiles).cast::<u8>(), size_of::<DropFiles>())
    };
    buf.extend_from_slice(header_bytes);
    for u in wide {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf
}

pub fn copy_file(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("الملف غير موجود للنسخ".into());
    }
    let payload = build_hdrop_bytes(path);
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return Err("تعذّر فتح حافظة Windows".into());
        }
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return Err("تعذّر تفريغ الحافظة".into());
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, payload.len());
        if hmem.is_null() {
            CloseClipboard();
            return Err("تعذّر تخصيص ذاكرة الحافظة".into());
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("تعذّر قفل ذاكرة الحافظة".into());
        }
        std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr.cast::<u8>(), payload.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_HDROP, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("تعذّر نسخ الملف إلى الحافظة".into());
        }
        CloseClipboard();
    }
    Ok(())
}

#[test]
fn hdrop_layout_valid() {
    let data = build_hdrop_bytes(Path::new("D:\\Clips\\test.mp4"));
    assert_eq!(size_of::<DropFiles>(), 20);
    assert_eq!(u32::from_le_bytes(data[0..4].try_into().unwrap()), 20);
    assert_eq!(i32::from_le_bytes(data[16..20].try_into().unwrap()), 1);
    // Must end with UTF-16 double-null terminator (4 zero bytes).
    assert_eq!(&data[data.len() - 4..], &[0, 0, 0, 0]);
}

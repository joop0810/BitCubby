//! Ordner auf Änderungen beobachten, ohne ihn zu sperren.
//!
//! Der Ordner wird mit FILE_SHARE_DELETE geöffnet: Er (oder ein übergeordneter
//! Ordner) lässt sich weiterhin löschen, umbenennen oder in den Papierkorb legen.

use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::util::wide;

pub struct Watch {
    dir: HANDLE,
    /// Wird signalisiert, wenn sich etwas geändert hat (für die Hauptschleife).
    pub event: HANDLE,
    // Feste Adressen: der Kernel schreibt hinein, solange eine Abfrage läuft.
    ov: Box<OVERLAPPED>,
    buf: Box<[u32; 1024]>,
}

const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES;

impl Watch {
    pub fn new(dir: &str) -> Option<Watch> {
        unsafe {
            let p = wide(dir);
            let h = CreateFileW(
                p.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                CloseHandle(h);
                return None;
            }
            let mut ov: Box<OVERLAPPED> = Box::new(zeroed());
            ov.hEvent = event;
            let mut w = Watch { dir: h, event, ov, buf: Box::new([0; 1024]) };
            if !w.arm() {
                return None; // Drop räumt auf
            }
            Some(w)
        }
    }

    fn arm(&mut self) -> bool {
        unsafe {
            ResetEvent(self.event);
            ReadDirectoryChangesW(
                self.dir,
                self.buf.as_mut_ptr().cast(),
                (self.buf.len() * 4) as u32,
                0,
                FILTER,
                null_mut(),
                &mut *self.ov,
                None,
            ) != 0
        }
    }

    /// Nach einer Meldung aufrufen. `false` = Beobachtung beendet (z. B. Ordner gelöscht).
    pub fn rearm(&mut self) -> bool {
        unsafe {
            let mut n = 0u32;
            if GetOverlappedResult(self.dir, &*self.ov, &mut n, 0) == 0 {
                return false;
            }
        }
        self.arm()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            // Laufende Abfrage abbrechen und abwarten, bevor der Puffer freigegeben wird
            if CancelIoEx(self.dir, &*self.ov) != 0 || GetLastError() != ERROR_NOT_FOUND {
                let mut n = 0u32;
                GetOverlappedResult(self.dir, &*self.ov, &mut n, 1);
            }
            CloseHandle(self.dir);
            CloseHandle(self.event);
        }
    }
}

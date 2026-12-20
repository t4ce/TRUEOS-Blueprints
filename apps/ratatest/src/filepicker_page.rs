//! Ratatest default first page hosting the `trueos-tui-filepicker` widget.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect};
#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
use trueos_tui_filepicker::EntryKind;
use trueos_tui_filepicker::{
    DEFAULT_PATH, DiskInfo, FilePicker, FilePickerWidget, FileSystem, FsEntry, MockFs, PickerKey,
    SelectionMode,
};

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
pub struct DemoFs {
    inner: MockFs,
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
impl DemoFs {
    pub fn new() -> Self {
        Self {
            inner: MockFs::sample_trueos(),
        }
    }
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
impl FileSystem for DemoFs {
    fn list_disks(&self) -> Result<Vec<DiskInfo>, String> {
        self.inner.list_disks()
    }

    fn list_dir(&self, disk: &DiskInfo, path: &str) -> Result<Vec<FsEntry>, String> {
        self.inner.list_dir(disk, path)
    }
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
pub struct DemoFs;

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
impl DemoFs {
    pub fn new() -> Self {
        Self
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
        const VTABLE: RawWakerVTable = RawWakerVTable::new(
            |p| RawWaker::new(p, &VTABLE),
            |_| {},
            |_| {},
            |_| {},
        );
        let raw = RawWaker::new(core::ptr::null(), &VTABLE);
        let waker = unsafe { Waker::from_raw(raw) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = core::pin::pin!(future);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(out) => return out,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
impl FileSystem for DemoFs {
    fn list_disks(&self) -> Result<Vec<DiskInfo>, String> {
        match Self::block_on(trueos::async_fs::list_mounts()) {
            Ok(mounts) if !mounts.is_empty() => Ok(mounts
                .into_iter()
                .map(|m| DiskInfo {
                    id: m.selector,
                    label: m.label,
                    primary: m.primary,
                    read_only: m.read_only,
                })
                .collect()),
            Ok(_) | Err(_) => {
                // If `fs-scope trueosfs` is not granted, expose the standard scoped root
                // so `apps/common` remains browsable immediately.
                Ok(vec![DiskInfo {
                    id: String::new(),
                    label: "DEFAULT".into(),
                    primary: true,
                    read_only: false,
                }])
            }
        }
    }

    fn list_dir(&self, disk: &DiskInfo, path: &str) -> Result<Vec<FsEntry>, String> {
        let query = if disk.id.is_empty() {
            path.to_owned()
        } else if path.is_empty() {
            disk.id.clone()
        } else {
            format!("{}/{path}", disk.id)
        };
        let listing = Self::block_on(trueos::async_fs::list_dir_typed(query.as_bytes()))
            .map_err(|code| format!("async_fs error {code} listing '{query}'"))?;
        Ok(listing
            .entries
            .into_iter()
            .map(|entry| {
                let kind = match entry.kind {
                    trueos::async_fs::NodeKind::Directory => EntryKind::Dir,
                    trueos::async_fs::NodeKind::File => EntryKind::File,
                };
                if kind == EntryKind::Dir {
                    FsEntry::dir(entry.name)
                } else {
                    let ctype = if entry.content_type == trueos::async_fs::ContentTypeId::NONE {
                        None
                    } else {
                        Some(format!("{:?}", entry.content_type))
                    };
                    FsEntry {
                        name: entry.name,
                        kind: EntryKind::File,
                        size: None,
                        content_type: ctype,
                    }
                }
            })
            .collect())
    }
}

pub type DemoFilePicker = FilePicker<DemoFs>;

pub fn new_picker() -> DemoFilePicker {
    FilePicker::with_initial_path(DemoFs::new(), DEFAULT_PATH, SelectionMode::MultiAny)
}

pub fn render(frame: &mut Frame, area: Rect, picker: &DemoFilePicker) {
    frame.render_widget(FilePickerWidget::new(picker), area);
}

/// Convert a crossterm key event into a `PickerKey` when the FilePicker page is focused.
pub fn map_key_event(key: KeyEvent, picker: &DemoFilePicker) -> Option<PickerKey> {
    if picker.is_filtering() {
        return match key.code {
            KeyCode::Esc => Some(PickerKey::Escape),
            KeyCode::Enter => Some(PickerKey::Enter),
            KeyCode::Backspace => Some(PickerKey::FilterBackspace),
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(PickerKey::FilterChar(ch))
            }
            _ => None,
        };
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => Some(PickerKey::Up),
        KeyCode::Down | KeyCode::Char('j') => Some(PickerKey::Down),
        KeyCode::PageUp => Some(PickerKey::PageUp),
        KeyCode::PageDown => Some(PickerKey::PageDown),
        KeyCode::Home => Some(PickerKey::Home),
        KeyCode::End => Some(PickerKey::End),
        KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => Some(PickerKey::Enter),
        KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => Some(PickerKey::Back),
        KeyCode::Char(' ') => Some(PickerKey::ToggleMark),
        KeyCode::Char('d') => Some(PickerKey::ToggleDisks),
        KeyCode::Char('m') => Some(PickerKey::CycleMode),
        KeyCode::Char('c') => Some(PickerKey::ClearSelection),
        KeyCode::Char('r') => Some(PickerKey::Refresh),
        KeyCode::Char('/') => Some(PickerKey::StartFilter),
        KeyCode::Char('o') => Some(PickerKey::Confirm),
        KeyCode::Esc if picker.is_disk_dropdown_open() || !picker.filter().is_empty() => {
            Some(PickerKey::Escape)
        }
        _ => None,
    }
}

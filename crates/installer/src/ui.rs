//! A few native task dialogs: all the user interface the setup program needs.

use std::path::PathBuf;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_SIZE_TO_CONTENT,
    TDF_USE_COMMAND_LINKS, TDF_VERIFICATION_FLAG_CHECKED, TD_ERROR_ICON, TD_INFORMATION_ICON, TD_SHIELD_ICON, TD_WARNING_ICON,
};
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};

#[derive(Clone, Copy)]
pub enum Icon {
    Shield,
    Info,
    Warning,
    Error,
}

/// Button identifier returned when the dialog is closed with Esc or the window's close box.
pub const CANCEL: i32 = 2;

#[derive(Default)]
pub struct Dialog {
    pub title: String,
    pub heading: String,
    pub content: String,
    pub icon: Option<Icon>,
    /// (identifier, label); shown as large command links when `command_links` is set.
    pub buttons: Vec<(i32, String)>,
    pub command_links: bool,
    pub radios: Vec<(i32, String)>,
    pub default_radio: i32,
    /// Checkbox text and its initial state.
    pub checkbox: Option<(String, bool)>,
    pub details: Option<(String, String)>,
    pub footer: Option<String>,
}

pub struct Answer {
    pub button: i32,
    pub radio: i32,
    pub checked: bool,
}

pub fn init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

impl Dialog {
    pub fn show(&self) -> Answer {
        let wide = |text: &str| HSTRING::from(text);
        let (title, heading, content) = (wide(&self.title), wide(&self.heading), wide(&self.content));
        let button_text: Vec<HSTRING> = self.buttons.iter().map(|(_, label)| wide(label)).collect();
        let radio_text: Vec<HSTRING> = self.radios.iter().map(|(_, label)| wide(label)).collect();
        let buttons: Vec<TASKDIALOG_BUTTON> = self
            .buttons
            .iter()
            .zip(&button_text)
            .map(|((id, _), text)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(text.as_ptr()) })
            .collect();
        let radios: Vec<TASKDIALOG_BUTTON> = self
            .radios
            .iter()
            .zip(&radio_text)
            .map(|((id, _), text)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(text.as_ptr()) })
            .collect();
        let checkbox = self.checkbox.as_ref().map(|(text, _)| wide(text));
        let details = self.details.as_ref().map(|(label, text)| (wide(label), wide(text)));
        let footer = self.footer.as_deref().map(wide);

        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT;
        if self.command_links {
            flags |= TDF_USE_COMMAND_LINKS;
        }
        if matches!(self.checkbox, Some((_, true))) {
            flags |= TDF_VERIFICATION_FLAG_CHECKED;
        }
        let icon = match self.icon {
            Some(Icon::Shield) => TD_SHIELD_ICON,
            Some(Icon::Info) => TD_INFORMATION_ICON,
            Some(Icon::Warning) => TD_WARNING_ICON,
            Some(Icon::Error) => TD_ERROR_ICON,
            None => PCWSTR::null(),
        };

        let config = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: HWND::default(),
            dwFlags: flags,
            pszWindowTitle: PCWSTR(title.as_ptr()),
            Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: icon },
            pszMainInstruction: PCWSTR(heading.as_ptr()),
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: self.buttons.first().map_or(0, |(id, _)| *id),
            cRadioButtons: radios.len() as u32,
            pRadioButtons: radios.as_ptr(),
            nDefaultRadioButton: self.default_radio,
            pszVerificationText: checkbox.as_ref().map_or(PCWSTR::null(), |text| PCWSTR(text.as_ptr())),
            pszExpandedInformation: details.as_ref().map_or(PCWSTR::null(), |(_, text)| PCWSTR(text.as_ptr())),
            pszCollapsedControlText: details.as_ref().map_or(PCWSTR::null(), |(label, _)| PCWSTR(label.as_ptr())),
            pszExpandedControlText: details.as_ref().map_or(PCWSTR::null(), |(label, _)| PCWSTR(label.as_ptr())),
            pszFooter: footer.as_ref().map_or(PCWSTR::null(), |text| PCWSTR(text.as_ptr())),
            ..Default::default()
        };

        let (mut button, mut radio) = (CANCEL, self.default_radio);
        let mut checked = windows::core::BOOL(0);
        let shown = unsafe { TaskDialogIndirect(&config, Some(&mut button), Some(&mut radio), Some(&mut checked)) };
        if shown.is_err() {
            button = CANCEL;
        }
        Answer { button, radio, checked: checked.as_bool() }
    }
}

/// Lets the user pick a folder; `None` if they cancel.
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dialog.SetTitle(&HSTRING::from(title));
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0 as *const _));
        path
    }
}

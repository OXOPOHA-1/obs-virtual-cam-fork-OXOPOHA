//! `obs-virtualcam-setup.exe`: installs, updates and removes OBS Virtual Camera.
//!
//! Run it without arguments for the window, or unattended:
//!
//! ```text
//! obs-virtualcam-setup.exe --silent [--cameras N] [--no-audio] [--obs-dir PATH]
//! obs-virtualcam-setup.exe --silent --uninstall
//! ```
//!
//! Exit codes: 0 done, 1 failed, 2 OBS Studio is running, 3 OBS Studio not found.

#![cfg(windows)]
#![windows_subsystem = "windows"]

use installer::cli::{parse_arguments, Arguments, HELP};
use installer::engine::{self, Options, Report};
use installer::lang::{self, Lang};
use installer::system;
use installer::ui::{self, Dialog, Icon};

include!(concat!(env!("OUT_DIR"), "/payload.rs"));

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn payload_names() -> Vec<&'static str> {
    FILES.iter().map(|(name, _)| *name).collect()
}

/// Appends to `%TEMP%\obs-virtualcam-setup.log`; failures to log are not worth reporting.
fn log(text: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("obs-virtualcam-setup.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{text}");
    }
}

fn log_outcome(action: &str, outcome: &Result<Report, String>) {
    match outcome {
        Ok(report) => log(&format!("[{VERSION}] {action}: ok\n  {}", report.lines.join("\n  "))),
        Err(error) => log(&format!("[{VERSION}] {action}: FAILED: {error}")),
    }
}

fn run_silent(arguments: &Arguments) -> i32 {
    let previous = system::previous_install();
    let obs_dir = arguments
        .obs_dir
        .clone()
        .or_else(|| previous.as_ref().map(|p| p.obs_dir.clone()).filter(|dir| system::is_obs_dir(dir)))
        .or_else(system::find_obs);
    let Some(obs_dir) = obs_dir.filter(|dir| system::is_obs_dir(dir)) else {
        log("OBS Studio was not found; pass --obs-dir");
        return 3;
    };
    if system::obs_running() {
        log("OBS Studio is running; close it first");
        return 2;
    }
    let options = Options {
        obs_dir,
        cameras: arguments.cameras.or(previous.as_ref().map(|p| p.cameras)).unwrap_or(1),
        audio: !arguments.no_audio && previous.as_ref().is_none_or(|p| p.audio),
        system: true,
    };
    let outcome = if arguments.uninstall {
        engine::uninstall(&options, &payload_names())
    } else {
        engine::install(&options, FILES, std::env::current_exe().ok().as_deref())
    };
    log_outcome(if arguments.uninstall { "uninstall" } else { "install" }, &outcome);
    if outcome.is_ok() {
        0
    } else {
        1
    }
}

const ID_INSTALL: i32 = 100;
const ID_CHOOSE: i32 = 101;
const ID_UNINSTALL: i32 = 102;
const ID_RETRY: i32 = 103;
const ID_CLOSE: i32 = 104;
const ID_CAMERA: i32 = 200; // + number of cameras

/// Shows the outcome of an install or uninstall.
fn show_result(lang: &Lang, outcome: Result<Report, String>, heading: &str, hint: &str) -> i32 {
    let (dialog, code) = match outcome {
        Ok(report) => (
            Dialog {
                heading: heading.into(),
                content: hint.into(),
                icon: Some(Icon::Info),
                details: Some((lang.details.into(), report.lines.join("\n"))),
                ..Default::default()
            },
            0,
        ),
        Err(error) => (Dialog { heading: lang.failed.into(), content: error, icon: Some(Icon::Error), ..Default::default() }, 1),
    };
    Dialog { title: lang.title.into(), buttons: vec![(ID_CLOSE, lang.close.into())], footer: Some(lang.footer.into()), ..dialog }.show();
    code
}

/// Blocks until OBS is closed or the user gives up. Returns `false` on cancel.
fn wait_for_obs_to_close(lang: &Lang) -> bool {
    while system::obs_running() {
        let answer = Dialog {
            title: lang.title.into(),
            heading: lang.obs_running.into(),
            content: lang.obs_running_hint.into(),
            icon: Some(Icon::Warning),
            buttons: vec![(ID_RETRY, lang.retry.into()), (ui::CANCEL, lang.cancel.into())],
            ..Default::default()
        }
        .show();
        if answer.button != ID_RETRY {
            return false;
        }
    }
    true
}

fn run_window(arguments: &Arguments) -> i32 {
    ui::init();
    let lang = arguments.lang.unwrap_or_else(lang::detect);
    let previous = system::previous_install();
    let mut obs_dir = arguments
        .obs_dir
        .clone()
        .or_else(|| previous.as_ref().map(|p| p.obs_dir.clone()).filter(|dir| system::is_obs_dir(dir)))
        .or_else(system::find_obs);
    let mut cameras = arguments.cameras.or(previous.as_ref().map(|p| p.cameras)).unwrap_or(1);
    let mut audio = !arguments.no_audio && previous.as_ref().is_none_or(|p| p.audio);

    if arguments.uninstall {
        let Some(obs_dir) = obs_dir else {
            return 3;
        };
        let confirm = Dialog {
            title: lang.title.into(),
            heading: lang.confirm_uninstall.into(),
            icon: Some(Icon::Warning),
            buttons: vec![(ID_UNINSTALL, lang.uninstall.into()), (ui::CANCEL, lang.cancel.into())],
            ..Default::default()
        }
        .show();
        if confirm.button != ID_UNINSTALL || !wait_for_obs_to_close(lang) {
            return 0;
        }
        let outcome = engine::uninstall(&Options { obs_dir, cameras, audio, system: true }, &payload_names());
        log_outcome("uninstall", &outcome);
        return show_result(lang, outcome, lang.removed, lang.removed_hint);
    }

    loop {
        let mut content = match &obs_dir {
            Some(dir) => {
                let version = system::obs_version(dir);
                let mut text = lang
                    .found
                    .replace("{version}", &version.map_or(String::new(), |(a, b, c)| format!("{a}.{b}.{c}")))
                    .replace("{path}", &dir.to_string_lossy());
                if version.is_some_and(|(major, _, _)| major < 30) {
                    text.push_str("\n\n");
                    text.push_str(lang.old_obs);
                }
                text
            }
            None => lang.not_found.to_string(),
        };
        if let Some(previous) = &previous {
            content.push_str("\n\n");
            content.push_str(&lang.already.replace("{version}", &previous.version));
        }
        for legacy in system::legacy_installs() {
            content.push_str("\n\n");
            content.push_str(&lang.will_replace.replace("{name}", &legacy.name));
        }
        if FILES.is_empty() {
            content.push_str("\n\n");
            content.push_str(lang.empty_payload);
        }

        let mut buttons = Vec::new();
        if obs_dir.is_some() && !FILES.is_empty() {
            buttons.push((ID_INSTALL, if previous.is_some() { lang.update } else { lang.install }.to_string()));
        }
        buttons.push((ID_CHOOSE, lang.choose.to_string()));
        if previous.is_some() {
            buttons.push((ID_UNINSTALL, lang.uninstall.to_string()));
        }
        buttons.push((ui::CANCEL, lang.cancel.to_string()));

        let answer = Dialog {
            title: lang.title.into(),
            heading: format!("OBS Virtual Camera {VERSION}"),
            content,
            icon: Some(Icon::Shield),
            buttons,
            radios: (1..=4).map(|count| (ID_CAMERA + count, lang.cameras[count as usize - 1].to_string())).collect(),
            default_radio: ID_CAMERA + cameras as i32,
            checkbox: Some((lang.audio.into(), audio)),
            footer: Some(lang.footer.into()),
            ..Default::default()
        }
        .show();
        cameras = (answer.radio - ID_CAMERA).clamp(1, 4) as u32;
        audio = answer.checked;

        match answer.button {
            ID_CHOOSE => {
                if let Some(chosen) = ui::pick_folder(lang.pick_title) {
                    if system::is_obs_dir(&chosen) {
                        obs_dir = Some(chosen);
                    } else {
                        Dialog {
                            title: lang.title.into(),
                            heading: lang.not_obs.into(),
                            icon: Some(Icon::Warning),
                            buttons: vec![(ID_CLOSE, lang.close.into())],
                            ..Default::default()
                        }
                        .show();
                    }
                }
            }
            ID_INSTALL | ID_UNINSTALL => {
                let Some(dir) = obs_dir.clone() else {
                    continue;
                };
                if !wait_for_obs_to_close(lang) {
                    continue;
                }
                let options = Options { obs_dir: dir, cameras, audio, system: true };
                return if answer.button == ID_INSTALL {
                    let outcome = engine::install(&options, FILES, std::env::current_exe().ok().as_deref());
                    log_outcome("install", &outcome);
                    show_result(lang, outcome, lang.done, lang.done_hint)
                } else {
                    let outcome = engine::uninstall(&options, &payload_names());
                    log_outcome("uninstall", &outcome);
                    show_result(lang, outcome, lang.removed, lang.removed_hint)
                };
            }
            _ => return 0,
        }
    }
}

fn main() {
    let arguments = match parse_arguments(std::env::args().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => {
            log(&format!("bad command line: {error}"));
            Dialog {
                title: lang::detect().title.into(),
                heading: error,
                content: HELP.into(),
                icon: Some(Icon::Error),
                ..Default::default()
            }
            .show();
            std::process::exit(1);
        }
    };
    if arguments.help {
        Dialog {
            title: lang::detect().title.into(),
            heading: format!("OBS Virtual Camera {VERSION}"),
            content: HELP.into(),
            icon: Some(Icon::Info),
            ..Default::default()
        }
        .show();
        return;
    }
    let code = if arguments.silent { run_silent(&arguments) } else { run_window(&arguments) };
    std::process::exit(code);
}

//! `reader-setup.exe`, published as `<cli>-setup-<version>-windows-<arch>.exe`: the Windows setup.
//! One click installs the desktop app and its CLI for the user, with no administrator, into
//! `%LOCALAPPDATA%\Programs\<Name>` (`install`), from one small window in the app's own look
//! (`window`): its icon, its name, one button. The button becomes the progress bar, and when it's
//! full the app opens and the setup goes. There is nothing to choose: the app offers the rest
//! (text recognition's models, being the PDF reader) when they matter.
//!
//! ```text
//! <setup>.exe [--silent | /S] [--dir <install folder>] [--log <file>] [--wait-pid <pid>] [--relaunch] [--notify-error] [--language <tag>]
//! <install folder>\uninstall.exe --uninstall [--silent] [--log <file>]
//! <setup>.exe --snap <png> [--state <state>] [--dark] [--scale <n>]   (the window, drawn offscreen)
//! ```
//!
//! Modelled on OpenCode (Rune)'s setup (`apps/installer`, `crates/win-install`): the app's files
//! unpack beside the install and take its place with a rename, running copies are asked to
//! close, and Windows Defender's check of the new exe runs before the first start.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod archive;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod register;
#[cfg(windows)]
mod running;
#[cfg(windows)]
mod window;

fn main() {
    #[cfg(windows)]
    std::process::exit(install::main());
    #[cfg(not(windows))]
    eprintln!("This setup installs the app on Windows; other systems use their own packages.");
}

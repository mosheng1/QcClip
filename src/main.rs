#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
// gpui 和 rustc 各自嵌入了 Windows 清单，MinGW ld 合并时的多条清单告警无害。
#![allow(linker_messages)]

extern crate gpui_kit as gpui;

mod app;
mod app_paths;
mod assets;
mod config;
mod config_runtime;
mod domain;
mod emoji;
mod hotkey;
pub mod i18n;
mod logging;
mod platform;
mod services;
mod state_runtime;
mod symbols;
mod ui;
mod window_material;
mod windows;

fn main() {
    if !services::updates::run_installer_if_requested() {
        app::run();
    }
}

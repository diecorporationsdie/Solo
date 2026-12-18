//! Solo — карманный локальный ИИ-движок, CLI-агент и автономный планировщик задач.
//!
//! Один бинарник: без аргументов открывает GUI, с аргументами работает как CLI.

mod audio;
mod client;
mod cli;
mod config;
mod commands;
mod context;
mod filedialog;
mod filetools;
mod gguf;
mod hardware;
mod icons;
mod llama_runner;
mod models;
mod onnx;
mod pipeline;
mod runtime;
mod sessions;
mod storage;
mod subagents;
mod taskstate;
mod tasks;
mod theme;
mod tools;
mod ui;
mod ui_actions;
mod ui_settings;
mod ui_session_agents;
mod ui_subagents;
mod ui_tasks;
mod voice;
mod workspace;
mod wraptext;

use clap::Parser;

fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();

    if args.len() > 1 {
        return run_cli(args);
    }

    if let Err(err) = run_gui() {
        eprintln!("Solo: не удалось открыть окно: {err}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn run_cli(args: Vec<std::ffi::OsString>) -> std::process::ExitCode {
    let parsed = match cli::Cli::try_parse_from(&args) {
        Ok(parsed) => parsed,
        Err(err) => {
            // Справка/версия — не ошибка, остальное печатаем в stderr.
            let _ = err.print();
            let code = if err.use_stderr() { 2u8 } else { 0u8 };
            return std::process::ExitCode::from(code);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("Solo: не удалось запустить tokio-рантайм: {err}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let code = runtime.block_on(cli::run(parsed));
    std::process::ExitCode::from(code.clamp(0, 255) as u8)
}

fn run_gui() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([820.0, 560.0])
            .with_title("Solo — локальный ИИ")
            .with_app_id("solo"),
        ..Default::default()
    };

    eframe::run_native(
        "Solo",
        options,
        Box::new(|cc| Ok(Box::new(ui::SoloApp::new(cc)))),
    )
}

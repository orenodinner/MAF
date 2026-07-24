use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use eframe::egui;
use exif::{In, Reader as ExifReader, Tag};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageReader, RgbImage};
use ravif::{Encoder, Img, RGBA8};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use walkdir::WalkDir;
use zip::ZipArchive;

const MAGIC: &[u8] = b"MAF0.1\n\0";
const HEADER_SIZE: usize = 4096;
const DEFAULT_AVIF_SPEED: u8 = 10;
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "tif", "tiff", "avif"];
const MAX_INDEX_SIZE: u64 = 64 * 1024 * 1024;
const MAX_MAF_PAGE_CHUNK_SIZE: u64 = 512 * 1024 * 1024;
const MAX_MAF_UPGRADE_INPUT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DEFAULT_COMIC_READING_ROOT: &str = r"A:\comic_readingNum";
const READING_ROUTE_BRIDGE: &str = include_str!("../scripts/infer_maf_reading_routes.py");

#[derive(Parser)]
#[command(name = "mafpack")]
#[command(about = "Pack manga ZIP/CBZ archives or image folders into MAF v0.1")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Legacy shorthand: input path when no subcommand is used.
    input: Option<PathBuf>,

    /// Legacy shorthand: output .maf path when no subcommand is used.
    output: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = PresetName::MangaStandardResized)]
    preset: PresetName,
    #[arg(long)]
    max_width: Option<u32>,
    #[arg(long)]
    max_height: Option<u32>,
    #[arg(long, value_enum, default_value_t = ResizePolicy::FitMax)]
    resize_policy: ResizePolicy,
    #[arg(long, value_enum, default_value_t = ResizeFilter::Lanczos3)]
    resize_filter: ResizeFilter,
    #[arg(long, value_enum, default_value_t = Sharpen::Light)]
    sharpen: Sharpen,
    #[arg(long, action = ArgAction::SetTrue)]
    no_tiling: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    validate: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    no_validate: bool,
    #[arg(long)]
    quiet: bool,
    #[arg(long)]
    threads: Option<usize>,
    #[arg(long, default_value_t = DEFAULT_AVIF_SPEED, value_parser = clap::value_parser!(u8).range(1..=10))]
    encode_speed: u8,
    #[arg(long, value_enum, default_value_t = OutputCodec::Avif)]
    codec: OutputCodec,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    author: Option<String>,
    #[arg(long)]
    language: Option<String>,
    #[arg(long, value_enum, default_value_t = ReadingDirection::Rtl)]
    reading_direction: ReadingDirection,
    #[arg(long, action = ArgAction::SetTrue)]
    infer_reading_route: bool,
    #[arg(long, default_value = DEFAULT_COMIC_READING_ROOT)]
    comic_reading_root: PathBuf,
    #[arg(long, default_value = "python")]
    python: PathBuf,
    #[arg(long, value_enum, default_value_t = ReadingRouteSpeech::Auto)]
    reading_route_speech: ReadingRouteSpeech,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
    reading_route_batch_size: u8,
}

#[derive(Subcommand)]
enum Command {
    Pack(PackArgs),
    Upgrade(UpgradeArgs),
    /// Add Production v2 grid routes and Panel Fusion v2 sweep counts without re-encoding images.
    AddRoutes(AddRoutesArgs),
    Inspect(InspectArgs),
    Gui,
}

#[derive(Parser, Clone)]
struct PackArgs {
    input: PathBuf,
    output: PathBuf,
    #[arg(long, value_enum, default_value_t = PresetName::MangaStandardResized)]
    preset: PresetName,
    #[arg(long)]
    max_width: Option<u32>,
    #[arg(long)]
    max_height: Option<u32>,
    #[arg(long, value_enum, default_value_t = ResizePolicy::FitMax)]
    resize_policy: ResizePolicy,
    #[arg(long, value_enum, default_value_t = ResizeFilter::Lanczos3)]
    resize_filter: ResizeFilter,
    #[arg(long, value_enum, default_value_t = Sharpen::Light)]
    sharpen: Sharpen,
    #[arg(long, action = ArgAction::SetTrue)]
    no_tiling: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    validate: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    no_validate: bool,
    #[arg(long)]
    quiet: bool,
    #[arg(long)]
    threads: Option<usize>,
    #[arg(long, default_value_t = DEFAULT_AVIF_SPEED, value_parser = clap::value_parser!(u8).range(1..=10))]
    encode_speed: u8,
    #[arg(long, value_enum, default_value_t = OutputCodec::Avif)]
    codec: OutputCodec,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    author: Option<String>,
    #[arg(long)]
    language: Option<String>,
    #[arg(long, value_enum, default_value_t = ReadingDirection::Rtl)]
    reading_direction: ReadingDirection,
    #[arg(long, action = ArgAction::SetTrue)]
    infer_reading_route: bool,
    #[arg(long, default_value = DEFAULT_COMIC_READING_ROOT)]
    comic_reading_root: PathBuf,
    #[arg(long, default_value = "python")]
    python: PathBuf,
    #[arg(long, value_enum, default_value_t = ReadingRouteSpeech::Auto)]
    reading_route_speech: ReadingRouteSpeech,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
    reading_route_batch_size: u8,
}

#[derive(Parser, Clone)]
struct UpgradeArgs {
    input: PathBuf,
    output: PathBuf,
    #[arg(long, value_enum, default_value_t = PresetName::MangaStandardResized)]
    preset: PresetName,
    #[arg(long)]
    max_width: Option<u32>,
    #[arg(long)]
    max_height: Option<u32>,
    #[arg(long, value_enum, default_value_t = ResizePolicy::FitMax)]
    resize_policy: ResizePolicy,
    #[arg(long, value_enum, default_value_t = ResizeFilter::Lanczos3)]
    resize_filter: ResizeFilter,
    #[arg(long, value_enum, default_value_t = Sharpen::Light)]
    sharpen: Sharpen,
    #[arg(long, action = ArgAction::SetTrue)]
    no_validate: bool,
    #[arg(long)]
    quiet: bool,
    #[arg(long)]
    threads: Option<usize>,
    #[arg(long, default_value_t = DEFAULT_AVIF_SPEED, value_parser = clap::value_parser!(u8).range(1..=10))]
    encode_speed: u8,
    #[arg(long, value_enum, default_value_t = OutputCodec::Avif)]
    codec: OutputCodec,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    author: Option<String>,
    #[arg(long)]
    language: Option<String>,
    #[arg(long, value_enum, default_value_t = ReadingDirection::Rtl)]
    reading_direction: ReadingDirection,
    #[arg(long, action = ArgAction::SetTrue)]
    infer_reading_route: bool,
    #[arg(long, default_value = DEFAULT_COMIC_READING_ROOT)]
    comic_reading_root: PathBuf,
    #[arg(long, default_value = "python")]
    python: PathBuf,
    #[arg(long, value_enum, default_value_t = ReadingRouteSpeech::Auto)]
    reading_route_speech: ReadingRouteSpeech,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
    reading_route_batch_size: u8,
}

#[derive(Parser, Clone)]
struct AddRoutesArgs {
    input: PathBuf,
    output: PathBuf,
    #[arg(long, action = ArgAction::SetTrue)]
    replace: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    no_validate: bool,
    #[arg(long)]
    quiet: bool,
    #[arg(long, default_value = DEFAULT_COMIC_READING_ROOT)]
    comic_reading_root: PathBuf,
    #[arg(long, default_value = "python")]
    python: PathBuf,
    #[arg(long, value_enum, default_value_t = ReadingRouteSpeech::Auto)]
    reading_route_speech: ReadingRouteSpeech,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
    reading_route_batch_size: u8,
}

#[derive(Parser)]
struct InspectArgs {
    maf: PathBuf,
    #[arg(long)]
    json: bool,
    #[arg(long, default_value_t = 10)]
    limit: usize,
}

#[derive(Copy, Clone, ValueEnum, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum PresetName {
    #[value(alias = "manga_standard_resized")]
    MangaStandardResized,
    #[value(alias = "manga_line_art_resized")]
    MangaLineArtResized,
    #[value(alias = "webtoon_resized")]
    WebtoonResized,
}

#[derive(Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResizePolicy {
    None,
    #[value(alias = "fit_width")]
    FitWidth,
    #[value(alias = "fit_height")]
    FitHeight,
    #[value(alias = "fit_max")]
    FitMax,
}

#[derive(Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResizeFilter {
    Lanczos3,
    Bicubic,
}

#[derive(Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Sharpen {
    None,
    Light,
    Medium,
}

#[derive(Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum OutputCodec {
    Avif,
    Webp,
    Jpeg,
    Png,
}

#[derive(Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReadingDirection {
    Rtl,
    Ltr,
    Vertical,
}

#[derive(Copy, Clone, ValueEnum, PartialEq, Eq)]
enum ReadingRouteSpeech {
    Heuristic,
    Auto,
    None,
}

#[derive(Clone)]
struct Preset {
    name: &'static str,
    max_width: u32,
    max_height: u32,
    image_quality: f32,
    image_chroma: &'static str,
}

#[derive(Clone)]
struct EffectivePackArgs {
    input: PathBuf,
    output: PathBuf,
    preset_name: PresetName,
    max_width: u32,
    max_height: u32,
    resize_policy: ResizePolicy,
    resize_filter: ResizeFilter,
    sharpen: Sharpen,
    validate: bool,
    quiet: bool,
    threads: Option<usize>,
    encode_speed: u8,
    codec: OutputCodec,
    title: Option<String>,
    author: Option<String>,
    language: Option<String>,
    reading_direction: ReadingDirection,
    reading_route: ReadingRouteOptions,
    reading_route_metadata: Option<Value>,
    source_metadata: Option<Value>,
    progress_log: Option<mpsc::Sender<WorkerMessage>>,
}

#[derive(Clone)]
struct ReadingRouteOptions {
    enabled: bool,
    engine_root: PathBuf,
    python: PathBuf,
    speech: ReadingRouteSpeech,
    batch_size: u8,
}

#[derive(Clone)]
struct PageInput {
    name: String,
    suffix: String,
    data: Vec<u8>,
}

struct EncodedVariant {
    role: &'static str,
    data: Vec<u8>,
    width: u32,
    height: u32,
    quality: f32,
    chroma: Option<&'static str>,
}

struct EncodedPage {
    page: Value,
    variants: Vec<EncodedVariant>,
}

#[derive(Serialize, Deserialize)]
struct Header {
    format: String,
    version: String,
    header_size: usize,
    index_offset: u64,
    index_size: u64,
    data_offset: u64,
    backup_index_offset: u64,
    backup_index_size: u64,
    page_count: usize,
}

fn main() -> Result<()> {
    install_panic_log_hook();
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Pack(args)) => pack(to_effective_from_pack(args)?)?,
        Some(Command::Upgrade(args)) => upgrade_maf(to_effective_from_upgrade(args)?)?,
        Some(Command::AddRoutes(args)) => add_routes_to_maf(args, None)?,
        Some(Command::Inspect(args)) => inspect(args)?,
        Some(Command::Gui) => open_gui()?,
        None => {
            if cli.input.is_none() && cli.output.is_none() {
                open_gui()?;
                return Ok(());
            }
            let input = cli
                .input
                .ok_or_else(|| anyhow!("input is required when no subcommand is used"))?;
            let output = cli
                .output
                .ok_or_else(|| anyhow!("output is required when no subcommand is used"))?;
            let args = EffectivePackArgs {
                input,
                output,
                preset_name: cli.preset,
                max_width: cli.max_width.unwrap_or(preset(cli.preset).max_width),
                max_height: cli.max_height.unwrap_or(preset(cli.preset).max_height),
                resize_policy: cli.resize_policy,
                resize_filter: cli.resize_filter,
                sharpen: cli.sharpen,
                validate: !cli.no_validate,
                quiet: cli.quiet,
                threads: cli.threads,
                encode_speed: cli.encode_speed,
                codec: cli.codec,
                title: cli.title,
                author: cli.author,
                language: cli.language,
                reading_direction: cli.reading_direction,
                reading_route: ReadingRouteOptions {
                    enabled: cli.infer_reading_route,
                    engine_root: cli.comic_reading_root,
                    python: cli.python,
                    speech: cli.reading_route_speech,
                    batch_size: cli.reading_route_batch_size,
                },
                reading_route_metadata: None,
                source_metadata: None,
                progress_log: None,
            };
            pack(args)?;
        }
    }
    Ok(())
}

#[derive(Clone)]
struct BatchOptions {
    root: PathBuf,
    preset_name: PresetName,
    max_width: u32,
    max_height: u32,
    resize_policy: ResizePolicy,
    resize_filter: ResizeFilter,
    sharpen: Sharpen,
    validate: bool,
    delete_sources: bool,
    overwrite: bool,
    encode_speed: u8,
    codec: OutputCodec,
    title: Option<String>,
    author: Option<String>,
    language: Option<String>,
    reading_direction: ReadingDirection,
    reading_route: ReadingRouteOptions,
}

#[derive(Clone)]
struct BatchSource {
    input: PathBuf,
    output: PathBuf,
    source_kind: SourceKind,
}

#[derive(Clone, Copy)]
enum SourceKind {
    Archive,
    ImageFolder,
    Maf,
    MafRoute,
}

enum WorkerMessage {
    Planned {
        total: usize,
    },
    Progress {
        current: usize,
        total: usize,
        input: PathBuf,
    },
    Skipped {
        input: PathBuf,
        reason: String,
    },
    Done {
        input: PathBuf,
        output: PathBuf,
    },
    Failed {
        input: PathBuf,
        error: String,
    },
    Log(String),
    Finished,
}

struct GuiApp {
    root: String,
    preset_name: PresetName,
    resize_policy: ResizePolicy,
    resize_filter: ResizeFilter,
    sharpen: Sharpen,
    max_width: u32,
    max_height: u32,
    validate: bool,
    delete_sources: bool,
    overwrite: bool,
    encode_speed: u8,
    codec: OutputCodec,
    title: String,
    author: String,
    language: String,
    reading_direction: ReadingDirection,
    infer_reading_route: bool,
    comic_reading_root: String,
    python: String,
    reading_route_speech: ReadingRouteSpeech,
    reading_route_batch_size: u8,
    running: bool,
    paused: Arc<AtomicBool>,
    receiver: Option<mpsc::Receiver<WorkerMessage>>,
    progress_current: usize,
    progress_total: usize,
    log: Vec<String>,
}

impl Default for GuiApp {
    fn default() -> Self {
        let preset_name = PresetName::MangaStandardResized;
        let preset_data = preset(preset_name);
        Self {
            root: String::new(),
            preset_name,
            resize_policy: ResizePolicy::FitMax,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::Light,
            max_width: preset_data.max_width,
            max_height: preset_data.max_height,
            validate: true,
            delete_sources: false,
            overwrite: false,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Avif,
            title: String::new(),
            author: String::new(),
            language: String::new(),
            reading_direction: ReadingDirection::Rtl,
            infer_reading_route: false,
            comic_reading_root: DEFAULT_COMIC_READING_ROOT.to_string(),
            python: "python".to_string(),
            reading_route_speech: ReadingRouteSpeech::Auto,
            reading_route_batch_size: 1,
            running: false,
            paused: Arc::new(AtomicBool::new(false)),
            receiver: None,
            progress_current: 0,
            progress_total: 0,
            log: Vec::new(),
        }
    }
}

fn open_gui() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([820.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "MAF Pack GUI",
        options,
        Box::new(|cc| {
            configure_japanese_fonts(&cc.egui_ctx);
            Ok(Box::<GuiApp>::default())
        }),
    )
    .map_err(|err| anyhow!("GUI failed: {err}"))
}

fn configure_japanese_fonts(ctx: &egui::Context) {
    let Some(font_bytes) = load_japanese_font() else {
        return;
    };

    let mut fonts = egui::FontDefinitions::default();
    let font_name = "japanese-system".to_string();
    fonts.font_data.insert(
        font_name.clone(),
        Arc::new(egui::FontData::from_owned(font_bytes)),
    );

    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, font_name.clone());
    }

    ctx.set_fonts(fonts);
}

fn load_japanese_font() -> Option<Vec<u8>> {
    for path in [
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
        r"C:\Windows\Fonts\YuGothR.ttc",
    ] {
        if let Ok(bytes) = fs::read(path) {
            return Some(bytes);
        }
    }
    None
}

fn install_panic_log_hook() {
    std::panic::set_hook(Box::new(|info| {
        append_app_log(&format!("panic: {info}"));
    }));
}

fn append_app_log(message: &str) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let line = format!("[{timestamp}] {message}\n");
    let log_path = app_log_path();
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn app_log_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("mafpack.log")))
        .unwrap_or_else(|| PathBuf::from("mafpack.log"))
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_worker_messages();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("MAF 一括変換");
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.label("対象フォルダ");
                ui.text_edit_singleline(&mut self.root);
                if ui.button("選択").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.root = path.to_string_lossy().to_string();
                    }
                }
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("プリセット");
                egui::ComboBox::from_id_salt("preset")
                    .selected_text(preset_label(self.preset_name))
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(
                                &mut self.preset_name,
                                PresetName::MangaStandardResized,
                                "標準漫画",
                            )
                            .clicked()
                        {
                            self.apply_preset_size();
                        }
                        if ui
                            .selectable_value(
                                &mut self.preset_name,
                                PresetName::MangaLineArtResized,
                                "線画優先",
                            )
                            .clicked()
                        {
                            self.apply_preset_size();
                        }
                        if ui
                            .selectable_value(
                                &mut self.preset_name,
                                PresetName::WebtoonResized,
                                "Webtoon",
                            )
                            .clicked()
                        {
                            self.apply_preset_size();
                        }
                    });

                ui.label("最大幅");
                ui.add(egui::DragValue::new(&mut self.max_width).range(1..=20000));
                ui.label("最大高");
                ui.add(egui::DragValue::new(&mut self.max_height).range(1..=40000));
            });

            ui.horizontal(|ui| {
                ui.label("縮小");
                egui::ComboBox::from_id_salt("resize_policy")
                    .selected_text(resize_policy_label(self.resize_policy))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.resize_policy,
                            ResizePolicy::FitMax,
                            "幅/高さに収める",
                        );
                        ui.selectable_value(
                            &mut self.resize_policy,
                            ResizePolicy::FitWidth,
                            "幅に収める",
                        );
                        ui.selectable_value(
                            &mut self.resize_policy,
                            ResizePolicy::FitHeight,
                            "高さに収める",
                        );
                        ui.selectable_value(
                            &mut self.resize_policy,
                            ResizePolicy::None,
                            "縮小しない",
                        );
                    });

                ui.label("フィルタ");
                egui::ComboBox::from_id_salt("resize_filter")
                    .selected_text(resize_filter_label(self.resize_filter))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.resize_filter,
                            ResizeFilter::Lanczos3,
                            "Lanczos3",
                        );
                        ui.selectable_value(
                            &mut self.resize_filter,
                            ResizeFilter::Bicubic,
                            "Bicubic",
                        );
                    });

                ui.label("シャープ");
                egui::ComboBox::from_id_salt("sharpen")
                    .selected_text(sharpen_label(self.sharpen))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.sharpen, Sharpen::Light, "弱");
                        ui.selectable_value(&mut self.sharpen, Sharpen::Medium, "中");
                        ui.selectable_value(&mut self.sharpen, Sharpen::None, "なし");
                    });
            });

            ui.horizontal(|ui| {
                ui.checkbox(&mut self.validate, "変換後に検証する");
                ui.checkbox(&mut self.overwrite, "既存MAFを上書きする");
                ui.checkbox(&mut self.delete_sources, "成功した変換元を削除する");
            });
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.infer_reading_route,
                    "漫画ページ経路を推論して格納する（ZIP・画像・経路なしMAF）",
                );
            });
            if self.infer_reading_route {
                ui.horizontal(|ui| {
                    ui.label("comic_readingNum");
                    ui.text_edit_singleline(&mut self.comic_reading_root);
                    if ui.button("選択").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_folder() {
                            self.comic_reading_root = path.to_string_lossy().to_string();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Python");
                    ui.text_edit_singleline(&mut self.python);
                    ui.label("台詞検出");
                    egui::ComboBox::from_id_salt("reading_route_speech")
                        .selected_text(reading_route_speech_label(self.reading_route_speech))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.reading_route_speech,
                                ReadingRouteSpeech::Heuristic,
                                "高速（非Production）",
                            );
                            ui.selectable_value(
                                &mut self.reading_route_speech,
                                ReadingRouteSpeech::Auto,
                                "Production v1（auto）",
                            );
                            ui.selectable_value(
                                &mut self.reading_route_speech,
                                ReadingRouteSpeech::None,
                                "台詞補正なし",
                            );
                        });
                    ui.label("GPUバッチ");
                    ui.add(egui::DragValue::new(&mut self.reading_route_batch_size).range(1..=16));
                });
            }
            ui.horizontal(|ui| {
                ui.label("エンコード速度");
                ui.add(
                    egui::Slider::new(&mut self.encode_speed, 1..=10).text("1=高圧縮 / 10=高速"),
                );
            });
            ui.horizontal(|ui| {
                ui.label("コーデック");
                egui::ComboBox::from_id_salt("codec")
                    .selected_text(codec_label(self.codec))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.codec, OutputCodec::Avif, "AVIF");
                        ui.selectable_value(&mut self.codec, OutputCodec::Webp, "WebP");
                        ui.selectable_value(&mut self.codec, OutputCodec::Jpeg, "JPEG");
                        ui.selectable_value(&mut self.codec, OutputCodec::Png, "PNG");
                    });
            });
            ui.horizontal(|ui| {
                ui.label("タイトル");
                ui.text_edit_singleline(&mut self.title);
                ui.label("作者");
                ui.text_edit_singleline(&mut self.author);
            });
            ui.horizontal(|ui| {
                ui.label("言語");
                ui.text_edit_singleline(&mut self.language);
                ui.label("読み方向");
                egui::ComboBox::from_id_salt("reading_direction")
                    .selected_text(reading_direction_label(self.reading_direction))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.reading_direction,
                            ReadingDirection::Rtl,
                            "右綴じ",
                        );
                        ui.selectable_value(
                            &mut self.reading_direction,
                            ReadingDirection::Ltr,
                            "左綴じ",
                        );
                        ui.selectable_value(
                            &mut self.reading_direction,
                            ReadingDirection::Vertical,
                            "縦スクロール",
                        );
                    });
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_start = !self.running && !self.root.trim().is_empty();
                if ui
                    .add_enabled(can_start, egui::Button::new("変換開始"))
                    .clicked()
                {
                    self.start_batch();
                }
                if self.running {
                    let paused_now = self.paused.load(Ordering::SeqCst);
                    let label = if paused_now { "再開" } else { "一時中断" };
                    if ui.button(label).clicked() {
                        self.paused.store(!paused_now, Ordering::SeqCst);
                        if paused_now {
                            self.log.push("再開しました。".to_string());
                        } else {
                            self.log.push(
                                "一時中断しました。現在の変換が終わった後に待機します。"
                                    .to_string(),
                            );
                        }
                    }
                }
            });

            if self.progress_total > 0 {
                let fraction = self.progress_current as f32 / self.progress_total as f32;
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .show_percentage()
                        .text(format!("{}/{}", self.progress_current, self.progress_total)),
                );
            }

            ui.separator();
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.label(line);
                    }
                });
        });

        if self.running {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

impl GuiApp {
    fn apply_preset_size(&mut self) {
        let preset_data = preset(self.preset_name);
        self.max_width = preset_data.max_width;
        self.max_height = preset_data.max_height;
    }

    fn start_batch(&mut self) {
        let root = PathBuf::from(self.root.trim());
        let options = BatchOptions {
            root,
            preset_name: self.preset_name,
            max_width: self.max_width,
            max_height: self.max_height,
            resize_policy: self.resize_policy,
            resize_filter: self.resize_filter,
            sharpen: self.sharpen,
            validate: self.validate,
            delete_sources: self.delete_sources,
            overwrite: self.overwrite,
            encode_speed: self.encode_speed,
            codec: self.codec,
            title: non_empty_string(&self.title),
            author: non_empty_string(&self.author),
            language: non_empty_string(&self.language),
            reading_direction: self.reading_direction,
            reading_route: ReadingRouteOptions {
                enabled: self.infer_reading_route,
                engine_root: PathBuf::from(self.comic_reading_root.trim()),
                python: PathBuf::from(self.python.trim()),
                speech: self.reading_route_speech,
                batch_size: self.reading_route_batch_size,
            },
        };
        let (sender, receiver) = mpsc::channel();
        let paused = Arc::clone(&self.paused);
        paused.store(false, Ordering::SeqCst);
        self.receiver = Some(receiver);
        self.running = true;
        self.progress_current = 0;
        self.progress_total = 0;
        self.log.clear();
        self.log.push("スキャンを開始しました。".to_string());
        thread::spawn(move || run_batch(options, paused, sender));
    }

    fn drain_worker_messages(&mut self) {
        let mut finished = false;
        if let Some(receiver) = &self.receiver {
            while let Ok(message) = receiver.try_recv() {
                match message {
                    WorkerMessage::Planned { total } => {
                        self.progress_total = total;
                        self.log.push(format!("変換対象: {total} 件"));
                    }
                    WorkerMessage::Progress {
                        current,
                        total,
                        input,
                    } => {
                        self.progress_current = current.saturating_sub(1);
                        self.progress_total = total;
                        self.log.push(format!(
                            "[{}/{}] 変換中: {}",
                            current,
                            total,
                            input.display()
                        ));
                    }
                    WorkerMessage::Skipped { input, reason } => {
                        self.log
                            .push(format!("スキップ: {} ({})", input.display(), reason));
                    }
                    WorkerMessage::Done { input, output } => {
                        self.progress_current = self.progress_current.saturating_add(1);
                        self.log
                            .push(format!("完了: {} -> {}", input.display(), output.display()));
                    }
                    WorkerMessage::Failed { input, error } => {
                        self.progress_current = self.progress_current.saturating_add(1);
                        self.log
                            .push(format!("失敗: {} ({})", input.display(), error));
                    }
                    WorkerMessage::Log(line) => {
                        self.log.push(line);
                    }
                    WorkerMessage::Finished => {
                        finished = true;
                        self.log.push("一括変換が終了しました。".to_string());
                    }
                }
            }
        }
        if finished {
            self.running = false;
            self.paused.store(false, Ordering::SeqCst);
            self.receiver = None;
        }
    }
}

fn run_batch(options: BatchOptions, paused: Arc<AtomicBool>, sender: mpsc::Sender<WorkerMessage>) {
    append_app_log(&format!("batch start: root={}", options.root.display()));
    let sources = match collect_batch_sources(&options, &sender) {
        Ok(sources) => sources,
        Err(error) => {
            let _ = sender.send(WorkerMessage::Failed {
                input: options.root,
                error: error.to_string(),
            });
            let _ = sender.send(WorkerMessage::Finished);
            return;
        }
    };

    let total = sources.len();
    let _ = sender.send(WorkerMessage::Planned { total });
    for (index, source) in sources.into_iter().enumerate() {
        while paused.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(250));
        }

        if source.output.exists() && !options.overwrite && !should_try_archive_split(&source.input)
        {
            let _ = sender.send(WorkerMessage::Skipped {
                input: source.input,
                reason: format!("出力先が既に存在します: {}", source.output.display()),
            });
            continue;
        }

        let _ = sender.send(WorkerMessage::Progress {
            current: index + 1,
            total,
            input: source.input.clone(),
        });
        append_app_log(&format!(
            "convert start [{}/{}]: {}",
            index + 1,
            total,
            source.input.display()
        ));

        let result = convert_batch_source(&options, &source, sender.clone());
        match result {
            Ok(outputs) => {
                if options.delete_sources {
                    let _ = sender.send(WorkerMessage::Log(format!(
                        "変換成功。変換元を削除中: {}",
                        source.input.display()
                    )));
                    if let Err(error) = delete_batch_source(&source) {
                        let _ = sender.send(WorkerMessage::Failed {
                            input: source.input.clone(),
                            error: format!("変換は成功しましたが削除に失敗しました: {error}"),
                        });
                        continue;
                    }
                    let _ = sender.send(WorkerMessage::Log(format!(
                        "変換元削除完了: {}",
                        source.input.display()
                    )));
                }
                if outputs.len() > 1 {
                    let _ = sender.send(WorkerMessage::Log(format!(
                        "複数巻変換完了: {} 件のMAFを作成",
                        outputs.len()
                    )));
                }
                let _ = sender.send(WorkerMessage::Done {
                    input: source.input,
                    output: outputs.first().cloned().unwrap_or(source.output),
                });
                append_app_log(&format!("convert done: {} outputs", outputs.len()));
            }
            Err(error) => {
                append_app_log(&format!(
                    "convert failed: {} ({})",
                    source.input.display(),
                    error
                ));
                let _ = sender.send(WorkerMessage::Failed {
                    input: source.input,
                    error: error.to_string(),
                });
            }
        }
    }
    append_app_log("batch finished");
    let _ = sender.send(WorkerMessage::Finished);
}

fn collect_batch_sources(
    options: &BatchOptions,
    sender: &mpsc::Sender<WorkerMessage>,
) -> Result<Vec<BatchSource>> {
    let root = &options.root;
    if !root.is_dir() {
        bail!("対象フォルダが存在しません: {}", root.display());
    }

    let mut sources = Vec::new();
    let mut image_dirs = HashSet::new();
    let mut scanned_files = 0usize;
    let mut archives = 0usize;
    let mut legacy_mafs = 0usize;
    let mut route_less_mafs = 0usize;
    let _ = sender.send(WorkerMessage::Log(format!(
        "スキャン中: {}",
        root.display()
    )));

    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if entry.file_type().is_file() {
            scanned_files += 1;
            if scanned_files == 1 || scanned_files % 100 == 0 {
                let _ = sender.send(WorkerMessage::Log(format!(
                    "スキャン中: {} 件確認済み ({})",
                    scanned_files,
                    path.display()
                )));
            }
            let Some(extension) = lower_extension(path) else {
                continue;
            };
            if extension == "maf" {
                match maf_needs_upgrade(path) {
                    Ok(true) => {
                        legacy_mafs += 1;
                        sources.push(BatchSource {
                            input: path.to_path_buf(),
                            output: upgraded_maf_output_path(path)?,
                            source_kind: SourceKind::Maf,
                        });
                    }
                    Ok(false) => {
                        if options.reading_route.enabled && !maf_has_reading_routes(path)? {
                            route_less_mafs += 1;
                            sources.push(BatchSource {
                                input: path.to_path_buf(),
                                output: routed_maf_output_path(path)?,
                                source_kind: SourceKind::MafRoute,
                            });
                        } else {
                            let reason = if options.reading_route.enabled {
                                "経路情報を格納済み"
                            } else {
                                "最新形式"
                            };
                            let _ = sender.send(WorkerMessage::Log(format!(
                                "MAFをスキップ（{reason}）: {}",
                                path.display()
                            )));
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(WorkerMessage::Log(format!(
                            "MAF判定をスキップ: {} ({})",
                            path.display(),
                            error
                        )));
                    }
                }
            } else if is_archive_extension(&extension) {
                let sibling_maf = path.with_extension("maf");
                if options.reading_route.enabled
                    && sibling_maf.is_file()
                    && maf_has_any_reading_routes(&sibling_maf).unwrap_or(false)
                    && !maf_has_reading_routes(&sibling_maf).unwrap_or(false)
                {
                    let _ = sender.send(WorkerMessage::Log(format!(
                        "アーカイブをスキップ（既存MAFを最新経路へ更新）: {}",
                        path.display()
                    )));
                    continue;
                }
                archives += 1;
                sources.push(BatchSource {
                    input: path.to_path_buf(),
                    output: path.with_extension("maf"),
                    source_kind: SourceKind::Archive,
                });
            } else if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
                if let Some(parent) = path.parent() {
                    image_dirs.insert(parent.to_path_buf());
                }
            }
        }
    }

    let _ = sender.send(WorkerMessage::Log(format!(
        "スキャン完了: ファイル {} 件、アーカイブ {} 件、旧MAF {} 件、経路なしMAF {} 件、画像フォルダ候補 {} 件",
        scanned_files,
        archives,
        legacy_mafs,
        route_less_mafs,
        image_dirs.len()
    )));

    for dir in image_dirs {
        sources.push(BatchSource {
            output: image_folder_output_path(&dir)?,
            input: dir,
            source_kind: SourceKind::ImageFolder,
        });
    }

    sources.sort_by(|a, b| {
        natord::compare(
            &a.input.to_string_lossy().to_lowercase(),
            &b.input.to_string_lossy().to_lowercase(),
        )
    });
    sources.dedup_by(|a, b| a.input == b.input);
    Ok(sources)
}

fn image_folder_output_path(dir: &Path) -> Result<PathBuf> {
    let name = dir
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("フォルダ名を取得できません: {}", dir.display()))?;
    let output_name = format!("{name}.maf");
    Ok(dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(output_name))
}

fn upgraded_maf_output_path(path: &Path) -> Result<PathBuf> {
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("MAFファイル名を取得できません: {}", path.display()))?;
    Ok(path.with_file_name(format!("{stem}.updated.maf")))
}

fn routed_maf_output_path(path: &Path) -> Result<PathBuf> {
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("MAFファイル名を取得できません: {}", path.display()))?;
    Ok(path.with_file_name(format!("{stem}.routed.maf")))
}

fn convert_batch_source(
    options: &BatchOptions,
    source: &BatchSource,
    sender: mpsc::Sender<WorkerMessage>,
) -> Result<Vec<PathBuf>> {
    if matches!(source.source_kind, SourceKind::MafRoute) {
        if source.output.exists() && options.overwrite {
            fs::remove_file(&source.output)
                .with_context(|| format!("既存MAFを削除できません: {}", source.output.display()))?;
        }
        add_routes_to_maf(
            AddRoutesArgs {
                input: source.input.clone(),
                output: source.output.clone(),
                replace: false,
                no_validate: !options.validate,
                quiet: true,
                comic_reading_root: options.reading_route.engine_root.clone(),
                python: options.reading_route.python.clone(),
                reading_route_speech: options.reading_route.speech,
                reading_route_batch_size: options.reading_route.batch_size,
            },
            Some(sender),
        )?;
        return Ok(vec![source.output.clone()]);
    }
    if matches!(source.source_kind, SourceKind::Maf) {
        if source.output.exists() && options.overwrite {
            fs::remove_file(&source.output)
                .with_context(|| format!("既存MAFを削除できません: {}", source.output.display()))?;
        }
        let mut args = args_for_group(options, &source.input, &source.output, sender.clone());
        args.source_metadata = Some(read_maf_index(&source.input)?["metadata"].clone());
        upgrade_maf(args)?;
        return Ok(vec![source.output.clone()]);
    }

    if matches!(source.source_kind, SourceKind::Archive) && should_try_archive_split(&source.input)
    {
        return convert_archive_source(options, source, sender);
    }

    if source.output.exists() && options.overwrite {
        fs::remove_file(&source.output)
            .with_context(|| format!("既存MAFを削除できません: {}", source.output.display()))?;
    }

    pack(EffectivePackArgs {
        input: source.input.clone(),
        output: source.output.clone(),
        preset_name: options.preset_name,
        max_width: options.max_width,
        max_height: options.max_height,
        resize_policy: options.resize_policy,
        resize_filter: options.resize_filter,
        sharpen: options.sharpen,
        validate: options.validate,
        quiet: true,
        threads: None,
        encode_speed: options.encode_speed,
        codec: options.codec,
        title: options.title.clone(),
        author: options.author.clone(),
        language: options.language.clone(),
        reading_direction: options.reading_direction,
        reading_route: options.reading_route.clone(),
        reading_route_metadata: None,
        source_metadata: None,
        progress_log: Some(sender),
    })?;
    Ok(vec![source.output.clone()])
}

fn convert_archive_source(
    options: &BatchOptions,
    source: &BatchSource,
    sender: mpsc::Sender<WorkerMessage>,
) -> Result<Vec<PathBuf>> {
    let archive = fs::canonicalize(&source.input)
        .with_context(|| format!("アーカイブが見つかりません: {}", source.input.display()))?;
    let _ = sender.send(WorkerMessage::Log(format!(
        "複数巻判定のため一時展開中: {}",
        archive.display()
    )));
    let extracted = extract_archive_with_7z(&archive)?;
    let groups = discover_volume_groups(extracted.path())?;
    if groups.len() <= 1 {
        let input_dir = groups
            .first()
            .map(|group| group.input.clone())
            .unwrap_or_else(|| extracted.path().to_path_buf());
        let _ = sender.send(WorkerMessage::Log(format!(
            "巻分割なし: 1冊として変換します ({})",
            input_dir.display()
        )));
        if source.output.exists() && options.overwrite {
            fs::remove_file(&source.output)
                .with_context(|| format!("既存MAFを削除できません: {}", source.output.display()))?;
        } else if source.output.exists() {
            bail!("出力先が既に存在します: {}", source.output.display());
        }
        pack(args_for_group(
            options,
            &input_dir,
            &source.output,
            sender.clone(),
        ))?;
        return Ok(vec![source.output.clone()]);
    }

    let mut outputs = Vec::new();
    let archive_stem = archive
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("book");
    let output_dir = archive
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(sanitize_file_stem(archive_stem));
    fs::create_dir_all(&output_dir)
        .with_context(|| format!("出力フォルダを作成できません: {}", output_dir.display()))?;
    let _ = sender.send(WorkerMessage::Log(format!(
        "複数巻を検出: {} 巻。出力先: {}",
        groups.len(),
        output_dir.display()
    )));

    for group in groups {
        let output = unique_volume_output_path(&output_dir, archive_stem, &group.label);
        if output.exists() && !options.overwrite {
            let _ = sender.send(WorkerMessage::Log(format!(
                "巻をスキップ: 出力先が既に存在します: {}",
                output.display()
            )));
            continue;
        }
        if output.exists() {
            fs::remove_file(&output)
                .with_context(|| format!("既存MAFを削除できません: {}", output.display()))?;
        }
        let _ = sender.send(WorkerMessage::Log(format!(
            "巻を変換中: {} -> {}",
            group.input.display(),
            output.display()
        )));
        pack(args_for_group(
            options,
            &group.input,
            &output,
            sender.clone(),
        ))?;
        outputs.push(output);
    }

    if outputs.is_empty() {
        bail!("変換できる巻がありませんでした: {}", archive.display());
    }
    Ok(outputs)
}

fn args_for_group(
    options: &BatchOptions,
    input: &Path,
    output: &Path,
    sender: mpsc::Sender<WorkerMessage>,
) -> EffectivePackArgs {
    EffectivePackArgs {
        input: input.to_path_buf(),
        output: output.to_path_buf(),
        preset_name: options.preset_name,
        max_width: options.max_width,
        max_height: options.max_height,
        resize_policy: options.resize_policy,
        resize_filter: options.resize_filter,
        sharpen: options.sharpen,
        validate: options.validate,
        quiet: true,
        threads: None,
        encode_speed: options.encode_speed,
        codec: options.codec,
        title: options.title.clone(),
        author: options.author.clone(),
        language: options.language.clone(),
        reading_direction: options.reading_direction,
        reading_route: options.reading_route.clone(),
        reading_route_metadata: None,
        source_metadata: None,
        progress_log: Some(sender),
    }
}

#[derive(Clone)]
struct VolumeGroup {
    input: PathBuf,
    label: String,
}

fn extract_archive_with_7z(archive: &Path) -> Result<TempDir> {
    let seven_zip = find_7z_exe().ok_or_else(|| {
        anyhow!("RAR/CBRまたは複数巻アーカイブの処理には7-Zipが必要です。7z.exeが見つかりません。")
    })?;
    let temp = tempfile::tempdir()?;
    let status = ProcessCommand::new(&seven_zip)
        .arg("x")
        .arg("-y")
        .arg(format!("-o{}", temp.path().display()))
        .arg(archive)
        .status()
        .with_context(|| format!("7-Zipを起動できません: {}", seven_zip.display()))?;
    if !status.success() {
        bail!("7-Zip展開に失敗しました: {}", archive.display());
    }
    Ok(temp)
}

fn find_7z_exe() -> Option<PathBuf> {
    for path in [
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
        "7z.exe",
        "7za.exe",
        "7zr.exe",
    ] {
        let candidate = PathBuf::from(path);
        if candidate.is_absolute() && candidate.exists() {
            return Some(candidate);
        }
        if !candidate.is_absolute()
            && ProcessCommand::new(&candidate)
                .arg("i")
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

fn discover_volume_groups(root: &Path) -> Result<Vec<VolumeGroup>> {
    let mut groups: HashMap<PathBuf, usize> = HashMap::new();
    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(extension) = lower_extension(path) else {
            continue;
        };
        if !IMAGE_EXTENSIONS.contains(&extension.as_str()) {
            continue;
        }
        let group_dir = choose_volume_group_dir(root, path);
        *groups.entry(group_dir).or_insert(0) += 1;
    }

    let mut result: Vec<VolumeGroup> = groups
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(input, _)| {
            let label = volume_label_for_path(root, &input);
            VolumeGroup { input, label }
        })
        .collect();
    result.sort_by(|a, b| natord::compare(&a.label.to_lowercase(), &b.label.to_lowercase()));
    if result.is_empty() {
        bail!("展開後に画像ファイルが見つかりませんでした。");
    }
    Ok(result)
}

fn choose_volume_group_dir(root: &Path, image_path: &Path) -> PathBuf {
    let parent = image_path.parent().unwrap_or(root);
    let ancestors: Vec<&Path> = parent
        .ancestors()
        .take_while(|path| *path != root)
        .collect();
    for dir in ancestors {
        if let Some(name) = dir.file_name().and_then(|value| value.to_str()) {
            if detect_single_volume_number(name).is_some() {
                return dir.to_path_buf();
            }
        }
    }
    parent.to_path_buf()
}

fn volume_label_for_path(root: &Path, group_dir: &Path) -> String {
    for component in group_dir
        .strip_prefix(root)
        .unwrap_or(group_dir)
        .components()
        .rev()
    {
        let name = component.as_os_str().to_string_lossy();
        if let Some(number) = detect_single_volume_number(&name) {
            return format!("v{number:02}");
        }
    }
    sanitize_file_stem(
        group_dir
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("volume"),
    )
}

fn detect_single_volume_number(name: &str) -> Option<u32> {
    let normalized = normalize_digits(name);
    let lower = normalized.to_ascii_lowercase();
    let runs = digit_runs(&normalized);
    if runs.is_empty() {
        return None;
    }
    if lower.contains('-') && runs.len() >= 2 {
        return None;
    }
    if lower.contains("vol")
        || lower.contains('v')
        || normalized.contains('巻')
        || normalized.contains('第')
        || runs.len() == 1
    {
        return runs.first().and_then(|value| value.parse::<u32>().ok());
    }
    None
}

fn normalize_digits(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '０' => '0',
            '１' => '1',
            '２' => '2',
            '３' => '3',
            '４' => '4',
            '５' => '5',
            '６' => '6',
            '７' => '7',
            '８' => '8',
            '９' => '9',
            _ => ch,
        })
        .collect()
}

fn digit_runs(value: &str) -> Vec<String> {
    let mut runs = Vec::new();
    let mut current = String::new();
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            runs.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

fn unique_volume_output_path(output_dir: &Path, archive_stem: &str, label: &str) -> PathBuf {
    let clean_label = sanitize_file_stem(label);
    let clean_stem = sanitize_file_stem(archive_stem);
    if output_dir
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| sanitize_file_stem(name) == clean_stem)
    {
        output_dir.join(format!("{clean_label}.maf"))
    } else {
        output_dir.join(format!("{clean_stem} {clean_label}.maf"))
    }
}

fn sanitize_file_stem(value: &str) -> String {
    let mut result = String::new();
    for ch in value.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            result.push('_');
        } else {
            result.push(ch);
        }
    }
    let trimmed = result.trim().trim_matches('.');
    if trimmed.is_empty() {
        "volume".to_string()
    } else {
        trimmed.to_string()
    }
}

fn delete_batch_source(source: &BatchSource) -> Result<()> {
    match source.source_kind {
        SourceKind::Archive | SourceKind::Maf | SourceKind::MafRoute => {
            fs::remove_file(&source.input)
                .with_context(|| format!("ファイルを削除できません: {}", source.input.display()))
        }
        SourceKind::ImageFolder => delete_supported_images_in_folder(&source.input),
    }
}

fn delete_supported_images_in_folder(folder: &Path) -> Result<()> {
    let mut deleted = 0usize;
    for entry in WalkDir::new(folder).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(extension) = lower_extension(path) else {
            continue;
        };
        if !IMAGE_EXTENSIONS.contains(&extension.as_str()) {
            continue;
        }
        fs::remove_file(path)
            .with_context(|| format!("画像ファイルを削除できません: {}", path.display()))?;
        deleted += 1;
    }
    if deleted == 0 {
        bail!(
            "削除対象の画像ファイルが見つかりません: {}",
            folder.display()
        );
    }
    Ok(())
}

fn preset_label(value: PresetName) -> &'static str {
    match value {
        PresetName::MangaStandardResized => "標準漫画",
        PresetName::MangaLineArtResized => "線画優先",
        PresetName::WebtoonResized => "Webtoon",
    }
}

fn resize_policy_label(value: ResizePolicy) -> &'static str {
    match value {
        ResizePolicy::None => "縮小しない",
        ResizePolicy::FitWidth => "幅に収める",
        ResizePolicy::FitHeight => "高さに収める",
        ResizePolicy::FitMax => "幅/高さに収める",
    }
}

fn resize_filter_label(value: ResizeFilter) -> &'static str {
    match value {
        ResizeFilter::Lanczos3 => "Lanczos3",
        ResizeFilter::Bicubic => "Bicubic",
    }
}

fn sharpen_label(value: Sharpen) -> &'static str {
    match value {
        Sharpen::None => "なし",
        Sharpen::Light => "弱",
        Sharpen::Medium => "中",
    }
}

fn codec_label(value: OutputCodec) -> &'static str {
    match value {
        OutputCodec::Avif => "AVIF",
        OutputCodec::Webp => "WebP",
        OutputCodec::Jpeg => "JPEG",
        OutputCodec::Png => "PNG",
    }
}

fn reading_direction_label(value: ReadingDirection) -> &'static str {
    match value {
        ReadingDirection::Rtl => "右綴じ",
        ReadingDirection::Ltr => "左綴じ",
        ReadingDirection::Vertical => "縦スクロール",
    }
}

fn reading_route_speech_label(value: ReadingRouteSpeech) -> &'static str {
    match value {
        ReadingRouteSpeech::Heuristic => "高速（非Production）",
        ReadingRouteSpeech::Auto => "Production v1（auto）",
        ReadingRouteSpeech::None => "台詞補正なし",
    }
}

fn reading_route_speech_name(value: ReadingRouteSpeech) -> &'static str {
    match value {
        ReadingRouteSpeech::Heuristic => "heuristic",
        ReadingRouteSpeech::Auto => "auto",
        ReadingRouteSpeech::None => "none",
    }
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn to_effective_from_pack(args: PackArgs) -> Result<EffectivePackArgs> {
    let preset_data = preset(args.preset);
    Ok(EffectivePackArgs {
        input: args.input,
        output: args.output,
        preset_name: args.preset,
        max_width: args.max_width.unwrap_or(preset_data.max_width),
        max_height: args.max_height.unwrap_or(preset_data.max_height),
        resize_policy: args.resize_policy,
        resize_filter: args.resize_filter,
        sharpen: args.sharpen,
        validate: !args.no_validate,
        quiet: args.quiet,
        threads: args.threads,
        encode_speed: args.encode_speed,
        codec: args.codec,
        title: args.title,
        author: args.author,
        language: args.language,
        reading_direction: args.reading_direction,
        reading_route: ReadingRouteOptions {
            enabled: args.infer_reading_route,
            engine_root: args.comic_reading_root,
            python: args.python,
            speech: args.reading_route_speech,
            batch_size: args.reading_route_batch_size,
        },
        reading_route_metadata: None,
        source_metadata: None,
        progress_log: None,
    })
}

fn to_effective_from_upgrade(args: UpgradeArgs) -> Result<EffectivePackArgs> {
    let preset_data = preset(args.preset);
    Ok(EffectivePackArgs {
        input: args.input.clone(),
        output: args.output,
        preset_name: args.preset,
        max_width: args.max_width.unwrap_or(preset_data.max_width),
        max_height: args.max_height.unwrap_or(preset_data.max_height),
        resize_policy: args.resize_policy,
        resize_filter: args.resize_filter,
        sharpen: args.sharpen,
        validate: !args.no_validate,
        quiet: args.quiet,
        threads: args.threads,
        encode_speed: args.encode_speed,
        codec: args.codec,
        title: args.title,
        author: args.author,
        language: args.language,
        reading_direction: args.reading_direction,
        reading_route: ReadingRouteOptions {
            enabled: args.infer_reading_route,
            engine_root: args.comic_reading_root,
            python: args.python,
            speech: args.reading_route_speech,
            batch_size: args.reading_route_batch_size,
        },
        reading_route_metadata: None,
        source_metadata: Some(read_maf_index(&args.input)?["metadata"].clone()),
        progress_log: None,
    })
}

fn preset(name: PresetName) -> Preset {
    match name {
        PresetName::MangaStandardResized => Preset {
            name: "manga_standard_resized",
            max_width: 1440,
            max_height: 4096,
            image_quality: 38.0,
            image_chroma: "yuv420",
        },
        PresetName::MangaLineArtResized => Preset {
            name: "manga_line_art_resized",
            max_width: 1440,
            max_height: 4096,
            image_quality: 32.0,
            image_chroma: "yuv444",
        },
        PresetName::WebtoonResized => Preset {
            name: "webtoon_resized",
            max_width: 1440,
            max_height: 8192,
            image_quality: 36.0,
            image_chroma: "yuv420",
        },
    }
}

fn upgrade_maf(args: EffectivePackArgs) -> Result<()> {
    send_pack_log(
        &args,
        format!("旧MAFを読み込み中: {}", args.input.display()),
    );
    let pages = read_maf_pages(&args.input)?;
    send_pack_log(
        &args,
        format!("旧MAF読み込み完了: {} ページを抽出", pages.len()),
    );
    pack_pages(args, pages)
}

fn maf_has_reading_routes(path: &Path) -> Result<bool> {
    let index = read_maf_index(path)?;
    Ok(
        index["extensions"]["comic_reading_route"].as_str() == Some("1.0")
            && index["reading_route"].is_object()
            && index["reading_route"]["model_versions"]["horizontal_sweep"].as_str()
                == Some("horizontal_sweep_production_panel_fusion_v2"),
    )
}

fn maf_has_any_reading_routes(path: &Path) -> Result<bool> {
    let index = read_maf_index(path)?;
    Ok(
        index["extensions"]["comic_reading_route"].as_str() == Some("1.0")
            && index["reading_route"].is_object(),
    )
}

fn add_routes_to_maf(
    args: AddRoutesArgs,
    progress_log: Option<mpsc::Sender<WorkerMessage>>,
) -> Result<()> {
    if args.input == args.output {
        bail!("入力MAFと出力MAFには別のパスを指定してください");
    }
    if args.output.exists() {
        bail!("出力先が既に存在します: {}", args.output.display());
    }
    if maf_needs_upgrade(&args.input)? {
        bail!(
            "旧形式MAFには先にupgradeを実行してください: {}",
            args.input.display()
        );
    }
    if maf_has_reading_routes(&args.input)? && !args.replace {
        bail!("このMAFには既に経路情報があります。置換する場合は--replaceを指定してください");
    }

    let mut index = read_maf_index(&args.input)?;
    let pages = read_maf_pages(&args.input)?;
    let reading_direction = match index["metadata"]["reading_direction"].as_str() {
        Some("ltr") => ReadingDirection::Ltr,
        Some("vertical") => ReadingDirection::Vertical,
        _ => ReadingDirection::Rtl,
    };
    let effective = EffectivePackArgs {
        input: args.input.clone(),
        output: args.output.clone(),
        preset_name: PresetName::MangaStandardResized,
        max_width: 1440,
        max_height: 4096,
        resize_policy: ResizePolicy::None,
        resize_filter: ResizeFilter::Lanczos3,
        sharpen: Sharpen::None,
        validate: !args.no_validate,
        quiet: args.quiet,
        threads: None,
        encode_speed: DEFAULT_AVIF_SPEED,
        codec: OutputCodec::Avif,
        title: None,
        author: None,
        language: None,
        reading_direction,
        reading_route: ReadingRouteOptions {
            enabled: true,
            engine_root: args.comic_reading_root,
            python: args.python,
            speech: args.reading_route_speech,
            batch_size: args.reading_route_batch_size,
        },
        reading_route_metadata: None,
        source_metadata: None,
        progress_log,
    };
    send_pack_log(
        &effective,
        format!("既存MAFへの経路推論を開始: {} ページ", pages.len()),
    );
    let (mut route_metadata, guides) = infer_reading_routes(&effective, &pages)?;
    let page_count = pages.len();
    // read_maf_pages returns the current image chunks verbatim. Move those
    // buffers into the writer after inference instead of reading/cloning the
    // whole book a second time.
    let chunks: Vec<Vec<u8>> = pages.into_iter().map(|page| page.data).collect();
    route_metadata["reading_direction"] = json!(reading_direction);
    let page_values = index["pages"]
        .as_array_mut()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    if page_values.len() != guides.len() || page_values.len() != chunks.len() {
        bail!("MAFページ数と推論結果数が一致しません");
    }
    for ((page, guide), chunk) in page_values.iter_mut().zip(guides).zip(&chunks) {
        let sha = sha256_hex(chunk);
        page["image"]["sha256"] = json!(sha);
        let mut guide = guide.ok_or_else(|| anyhow!("一部ページの経路がありません"))?;
        guide["bound_image_sha256"] = json!(sha);
        page["guide"] = guide;
    }
    if !index["extensions"].is_object() {
        index["extensions"] = json!({});
    }
    index["extensions"]["comic_reading_route"] = json!("1.0");
    index["reading_route"] = route_metadata;
    write_maf_with_preserved_images(&args.output, index, &chunks)?;
    if effective.validate {
        validate_maf(&args.output)?;
    }
    let size_mb = fs::metadata(&args.output)?.len() as f64 / (1024.0 * 1024.0);
    send_pack_log(
        &effective,
        format!(
            "経路追加完了（画像再圧縮なし）: {} ({size_mb:.2} MiB, {} pages)",
            args.output.display(),
            page_count
        ),
    );
    if !effective.quiet {
        println!(
            "Added reading routes to {} ({:.2} MiB, {} pages; image chunks preserved)",
            args.output.display(),
            size_mb,
            page_count
        );
    }
    Ok(())
}

#[cfg(test)]
fn read_current_maf_image_chunks(input: &Path, index: &Value) -> Result<Vec<Vec<u8>>> {
    let pages = index["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    let mut file = File::open(input)?;
    let file_size = file.metadata()?.len();
    let mut chunks = Vec::with_capacity(pages.len());
    let mut total = 0_u64;
    for (page_index, page) in pages.iter().enumerate() {
        if !page["image"].is_object()
            || page["full"].is_object()
            || page["preview"].is_object()
            || page["thumbnail"].is_object()
        {
            bail!(
                "経路だけを追加できるのは1ページ1 imageチャンクの現行MAFです: page {}",
                page_index + 1
            );
        }
        let offset = page["image"]["offset"]
            .as_u64()
            .ok_or_else(|| anyhow!("image offsetがありません: page {}", page_index + 1))?;
        let size = page["image"]["size"]
            .as_u64()
            .ok_or_else(|| anyhow!("image sizeがありません: page {}", page_index + 1))?;
        if size > MAX_MAF_PAGE_CHUNK_SIZE
            || offset.checked_add(size).is_none_or(|end| end > file_size)
        {
            bail!("画像チャンク範囲が不正です: page {}", page_index + 1);
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| anyhow!("画像チャンク合計サイズがオーバーフローしました"))?;
        if total > MAX_MAF_UPGRADE_INPUT_BYTES {
            bail!("MAF入力が大きすぎます: {total} bytes");
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0_u8; size as usize];
        file.read_exact(&mut data)?;
        chunks.push(data);
    }
    Ok(chunks)
}

fn write_maf_with_preserved_images(
    output: &Path,
    mut index: Value,
    chunks: &[Vec<u8>],
) -> Result<()> {
    let data_size: u64 = chunks.iter().map(|chunk| chunk.len() as u64).sum();
    let page_count = chunks.len();
    let mut data_offset = HEADER_SIZE as u64;
    for _ in 0..20 {
        let mut cursor = data_offset;
        let pages = index["pages"]
            .as_array_mut()
            .ok_or_else(|| anyhow!("index pages is not an array"))?;
        for (page, chunk) in pages.iter_mut().zip(chunks) {
            page["image"]["offset"] = json!(cursor);
            page["image"]["size"] = json!(chunk.len());
            cursor += chunk.len() as u64;
        }
        let index_data = serde_json::to_vec(&index)?;
        let next_data_offset = HEADER_SIZE as u64 + index_data.len() as u64;
        if next_data_offset == data_offset {
            let backup_index_offset = data_offset + data_size;
            let header = Header {
                format: "MAF".to_string(),
                version: "0.1".to_string(),
                header_size: HEADER_SIZE,
                index_offset: HEADER_SIZE as u64,
                index_size: index_data.len() as u64,
                data_offset,
                backup_index_offset,
                backup_index_size: index_data.len() as u64,
                page_count,
            };
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            let parent = output.parent().unwrap_or_else(|| Path::new("."));
            let mut temp = NamedTempFile::new_in(parent)?;
            write_header(&mut temp, &header)?;
            temp.write_all(&index_data)?;
            for chunk in chunks {
                temp.write_all(chunk)?;
            }
            temp.write_all(&index_data)?;
            temp.persist(output)?;
            return Ok(());
        }
        data_offset = next_data_offset;
    }
    bail!("Could not stabilize MAF offsets while adding routes.")
}

fn pack(args: EffectivePackArgs) -> Result<()> {
    let input = fs::canonicalize(&args.input).with_context(|| {
        format!(
            "input does not exist or is not readable: {}",
            args.input.display()
        )
    })?;
    send_pack_log(&args, format!("入力を読み込み中: {}", input.display()));
    let pages = read_input_pages(&input)?;
    send_pack_log(
        &args,
        format!("入力読み込み完了: {} ページを検出", pages.len()),
    );
    pack_pages(args, pages)
}

fn pack_pages(mut args: EffectivePackArgs, pages: Vec<PageInput>) -> Result<()> {
    let input = fs::canonicalize(&args.input).unwrap_or_else(|_| args.input.clone());
    let output = args.output.clone();
    let preset_data = preset(args.preset_name);
    let total = pages.len();
    let route_guides = if args.reading_route.enabled {
        send_pack_log(
            &args,
            format!(
                "漫画ページ経路の推論を開始: {} ページ / engine={} / speech={} / batch={}",
                total,
                args.reading_route.engine_root.display(),
                reading_route_speech_name(args.reading_route.speech),
                args.reading_route.batch_size,
            ),
        );
        let (mut metadata, guides) = infer_reading_routes(&args, &pages)?;
        metadata["reading_direction"] = json!(args.reading_direction);
        args.reading_route_metadata = Some(metadata);
        send_pack_log(
            &args,
            format!("漫画ページ経路の推論完了: {} ページ", guides.len()),
        );
        guides
    } else {
        vec![None; total]
    };
    let worker_threads = worker_threads_for(&args, total);
    let worker_stack_size = 16 * 1024 * 1024;
    send_pack_log(
        &args,
        format!(
            "エンコード開始: {} ページ / codec={} / preset={} / threads={} / stack={}MiB",
            total,
            codec_name(args.codec),
            preset_data.name,
            worker_threads,
            worker_stack_size / 1024 / 1024
        ),
    );

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_threads)
        .stack_size(worker_stack_size)
        .build()
        .context("failed to configure rayon thread pool")?;

    let encoded_results: Vec<Result<EncodedPage>> = pool.install(|| {
        pages
            .par_iter()
            .enumerate()
            .map(|(index, page_input)| {
                if !args.quiet {
                    eprintln!("[{}/{}] {}", index + 1, total, page_input.name);
                }
                send_pack_log(
                    &args,
                    format!(
                        "[{}/{}] ページ処理中: {}",
                        index + 1,
                        total,
                        page_input.name
                    ),
                );
                encode_page(
                    page_input,
                    index,
                    &args,
                    &preset_data,
                    route_guides[index].as_ref(),
                )
                .with_context(|| format!("failed to encode {}", page_input.name))
            })
            .collect()
    });
    let encoded_pages: Vec<EncodedPage> = encoded_results.into_iter().collect::<Result<_>>()?;
    send_pack_log(&args, "全ページのエンコード完了".to_string());

    send_pack_log(&args, "Indexを作成中".to_string());
    let (header, index_data, backup_index_data) =
        assign_offsets_and_indexes(&args, &preset_data, &input, &encoded_pages)?;
    send_pack_log(&args, format!("MAFを書き込み中: {}", output.display()));
    write_maf(
        &output,
        &header,
        &index_data,
        &backup_index_data,
        &encoded_pages,
    )?;
    if args.validate {
        send_pack_log(&args, "出力ファイルを検証中".to_string());
        validate_maf(&output)?;
    }
    if !args.quiet {
        let size_mb = fs::metadata(&output)?.len() as f64 / (1024.0 * 1024.0);
        println!(
            "Wrote {} ({:.2} MiB, {} pages)",
            output.display(),
            size_mb,
            encoded_pages.len()
        );
    }
    let size_mb = fs::metadata(&output)?.len() as f64 / (1024.0 * 1024.0);
    send_pack_log(
        &args,
        format!(
            "変換完了: {} ({:.2} MiB, {} pages)",
            output.display(),
            size_mb,
            encoded_pages.len()
        ),
    );
    Ok(())
}

fn infer_reading_routes(
    args: &EffectivePackArgs,
    pages: &[PageInput],
) -> Result<(Value, Vec<Option<Value>>)> {
    let engine_root = fs::canonicalize(&args.reading_route.engine_root).with_context(|| {
        format!(
            "comic_readingNumが見つかりません: {}",
            args.reading_route.engine_root.display()
        )
    })?;
    let inference_program = engine_root
        .join("tools")
        .join("infer_mask2former_instance_order_poc.py");
    if !inference_program.is_file() {
        bail!(
            "comic_readingNumの推論プログラムが見つかりません: {}",
            inference_program.display()
        );
    }

    let cache_key = reading_route_cache_key(
        &engine_root,
        pages,
        args.reading_route.speech,
        args.reading_route.batch_size,
    )?;
    let cache_dir = engine_root.join(".cache").join("maf_reading_routes");
    let cache_path = cache_dir.join(format!("{cache_key}.json"));
    if cache_path.is_file() {
        match fs::read(&cache_path)
            .context("経路キャッシュを読めません")
            .and_then(|bytes| Ok(serde_json::from_slice::<Value>(&bytes)?))
            .and_then(|bundle| parse_route_bundle(&bundle, pages))
        {
            Ok(routes) => {
                send_pack_log(
                    args,
                    format!("漫画ページ経路キャッシュを再利用: {}", cache_path.display()),
                );
                return Ok(routes);
            }
            Err(error) => {
                send_pack_log(
                    args,
                    format!("経路キャッシュを無視して再推論します: {error}"),
                );
            }
        }
    }

    let temp = tempfile::tempdir().context("推論用一時フォルダを作成できません")?;
    let input_dir = temp.path().join("pages");
    let work_dir = temp.path().join("work");
    let bridge_path = temp.path().join("infer_maf_reading_routes.py");
    let output_path = temp.path().join("reading_routes.json");
    fs::create_dir_all(&input_dir)?;
    fs::create_dir_all(&work_dir)?;
    fs::write(&bridge_path, READING_ROUTE_BRIDGE)?;

    prepare_inference_pages(pages, &input_dir)?;

    let python = if args.reading_route.python.as_os_str().is_empty() {
        Path::new("python")
    } else {
        args.reading_route.python.as_path()
    };
    let mut child = ProcessCommand::new(python)
        .arg("-u")
        .arg(&bridge_path)
        .arg("--engine-root")
        .arg(&engine_root)
        .arg("--input-dir")
        .arg(&input_dir)
        .arg("--work-dir")
        .arg(&work_dir)
        .arg("--output")
        .arg(&output_path)
        .arg("--speech-text")
        .arg(reading_route_speech_name(args.reading_route.speech))
        .arg("--batch-size")
        .arg(args.reading_route.batch_size.max(1).to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Pythonを起動できません: {}", python.display()))?;

    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("推論プロセスのstderrを取得できません"))?;
    let stderr_reader = thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            lines.push(line);
            if lines.len() > 80 {
                lines.remove(0);
            }
        }
        lines
    });
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("推論プロセスのstdoutを取得できません"))?;
    for line in BufReader::new(stdout).lines() {
        send_pack_log(args, format!("推論: {}", line?));
    }
    let status = child.wait()?;
    let stderr_lines = stderr_reader
        .join()
        .map_err(|_| anyhow!("推論stderr readerが異常終了しました"))?;
    if !status.success() {
        let detail = stderr_lines
            .into_iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        bail!("漫画ページ経路の推論に失敗しました (exit={status}):\n{detail}");
    }

    let bundle_bytes = fs::read(&output_path)
        .with_context(|| format!("経路出力が見つかりません: {}", output_path.display()))?;
    let bundle: Value = serde_json::from_slice(&bundle_bytes)?;
    let routes = parse_route_bundle(&bundle, pages)?;
    if fs::create_dir_all(&cache_dir).is_ok() {
        let _ = fs::remove_file(&cache_path);
        if let Ok(mut cache) = NamedTempFile::new_in(&cache_dir) {
            if cache.write_all(&bundle_bytes).is_ok() && cache.persist(&cache_path).is_ok() {
                send_pack_log(
                    args,
                    format!("漫画ページ経路キャッシュを保存: {}", cache_path.display()),
                );
            }
        }
    }
    Ok(routes)
}

fn parse_route_bundle(bundle: &Value, pages: &[PageInput]) -> Result<(Value, Vec<Option<Value>>)> {
    let metadata = bundle["reading_route"]
        .as_object()
        .ok_or_else(|| anyhow!("経路出力にreading_routeがありません"))?;
    let page_routes = bundle["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("経路出力にpagesがありません"))?;
    if page_routes.len() != pages.len() {
        bail!(
            "推論ページ数が一致しません: input={} route={}",
            pages.len(),
            page_routes.len()
        );
    }
    let mut guides = vec![None; pages.len()];
    for route in page_routes {
        let index = route["page_index"]
            .as_u64()
            .ok_or_else(|| anyhow!("経路ページにpage_indexがありません"))?
            as usize;
        if index >= guides.len() || guides[index].is_some() {
            bail!("経路ページ番号が不正または重複しています: {index}");
        }
        let guide = route["guide"]
            .as_object()
            .ok_or_else(|| anyhow!("経路ページ{index}にguideがありません"))?;
        guides[index] = Some(Value::Object(guide.clone()));
    }
    if guides.iter().any(Option::is_none) {
        bail!("一部ページの経路が生成されませんでした");
    }
    Ok((Value::Object(metadata.clone()), guides))
}

fn prepare_inference_pages(pages: &[PageInput], input_dir: &Path) -> Result<()> {
    for (index, page) in pages.iter().enumerate() {
        // Current MAF pages are often AVIF even when source_name is a .jpg.
        // Keep this encoded chunk intact and let the inference Python process
        // decode it through pillow-avif-plugin. Rust's image decoder is not
        // reliable for every AVIF encoder variant found in older MAF files.
        if page.suffix.eq_ignore_ascii_case("avif") {
            fs::write(
                input_dir.join(format!("p{:05}.avif", index + 1)),
                &page.data,
            )?;
            continue;
        }
        let direct_copy = matches!(page.suffix.as_str(), "jpg" | "jpeg" | "png" | "webp")
            && exif_orientation_value(&page.data) == 1;
        if direct_copy {
            fs::write(
                input_dir.join(format!("p{:05}.{}", index + 1, page.suffix)),
                &page.data,
            )?;
            continue;
        }

        let source_format = image::guess_format(&page.data)
            .with_context(|| format!("推論用画像形式を判定できません: {}", page.name))?;
        let decoded = ImageReader::with_format(Cursor::new(&page.data), source_format)
            .decode()
            .with_context(|| format!("推論用画像を読めません: {}", page.name))?;
        let normalized = apply_exif_orientation(decoded, &page.data).to_rgb8();
        let output = input_dir.join(format!("p{:05}.png", index + 1));
        let mut file = File::create(&output)?;
        PngEncoder::new(&mut file).write_image(
            normalized.as_raw(),
            normalized.width(),
            normalized.height(),
            ExtendedColorType::Rgb8,
        )?;
    }
    Ok(())
}

fn reading_route_cache_key(
    engine_root: &Path,
    pages: &[PageInput],
    speech: ReadingRouteSpeech,
    batch_size: u8,
) -> Result<String> {
    let mut digest = Sha256::new();
    digest.update(b"maf-reading-route-cache-v4-grid-production-v2-sweep-panel-fusion-v2\0");
    digest.update(READING_ROUTE_BRIDGE.as_bytes());
    digest.update(reading_route_speech_name(speech).as_bytes());
    digest.update([batch_size.max(1)]);
    for page in pages {
        digest.update((page.data.len() as u64).to_le_bytes());
        digest.update(&page.data);
    }
    for relative in [
        "config/production_inference_v1.json",
        "tools/infer_mask2former_instance_order_poc.py",
        "tools/infer_grid_route_ranker_batch.py",
        "tools/infer_horizontal_sweep_v6.py",
        "tools/infer_grid_route_ranker.py",
        "tools/infer_segmentation_order_poc.py",
        "src/manga_reading_engine",
        "models/trained/mask2former_integrated_v1",
        "models/trained/reading_order_integrated_v1.json",
        "models/trained/candidate_action_integrated_v1.joblib",
        "models/trained/combined_onepage_frame_v3/best.pt",
        "models/trained/panel_count_integrated_v1/best.pt",
        "models/trained/grid_route_v1/best.pt",
        "models/trained/grid_route_ranker_v1.joblib",
        "models/trained/grid_row_panel_v1.joblib",
        "models/trained/grid_row_core_v4_preserved/best.pt",
        "models/trained/row34_boundary_direct_v1.joblib",
        "models/trained/row34_production_stacker_v2_robust.joblib",
        "models/trained/full_page_binary_v2/best.pt",
        "models/trained/row34_boundary_heatmap_v3/best.pt",
        "models/trained/row34_boundary_heatmap_rescue_v3.json",
        "models/trained/row34_safe_recovery_v4.joblib",
        "models/trained/horizontal_sweep_v1/best.pt",
        "models/trained/horizontal_sweep_count_v3_continual/best.pt",
        "models/trained/grid_row_integrated_v3/best.pt",
        "models/trained/horizontal_sweep_row_fusion_v1.joblib",
        "models/trained/horizontal_sweep_production_panel_fusion_v2.joblib",
    ] {
        update_path_metadata_digest(&mut digest, &engine_root.join(relative))?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn update_path_metadata_digest(digest: &mut Sha256, path: &Path) -> Result<()> {
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if entry.path().is_file() {
                update_path_metadata_digest(digest, &entry.path())?;
            }
        }
        return Ok(());
    }
    let metadata = fs::metadata(path)
        .with_context(|| format!("推論モデルが見つかりません: {}", path.display()))?;
    digest.update(path.to_string_lossy().as_bytes());
    digest.update(metadata.len().to_le_bytes());
    if let Ok(modified) = metadata.modified()
        && let Ok(duration) = modified.duration_since(UNIX_EPOCH)
    {
        digest.update(duration.as_secs().to_le_bytes());
        digest.update(duration.subsec_nanos().to_le_bytes());
    }
    Ok(())
}

fn worker_threads_for(args: &EffectivePackArgs, page_count: usize) -> usize {
    if let Some(threads) = args.threads {
        return threads.max(1);
    }
    let available = thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(4)
        .max(1);
    let codec_cap = match args.codec {
        OutputCodec::Avif => 4,
        OutputCodec::Webp | OutputCodec::Jpeg | OutputCodec::Png => 8,
    };
    let page_cap = page_count.max(1);
    available.min(codec_cap).min(page_cap).max(1)
}

fn send_pack_log(args: &EffectivePackArgs, message: String) {
    append_app_log(&message);
    if let Some(sender) = &args.progress_log {
        let _ = sender.send(WorkerMessage::Log(message));
    }
}

fn read_input_pages(input: &Path) -> Result<Vec<PageInput>> {
    let mut pages = Vec::new();
    if input.is_dir() {
        for entry in WalkDir::new(input).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Some(suffix) = lower_extension(path) else {
                continue;
            };
            if !IMAGE_EXTENSIONS.contains(&suffix.as_str()) {
                continue;
            }
            let data = fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let name = path
                .strip_prefix(input)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            pages.push(PageInput { name, suffix, data });
        }
    } else if input.is_file() {
        let ext = lower_extension(input).unwrap_or_default();
        if ext == "maf" {
            return read_maf_pages(input);
        }
        if ext != "zip" && ext != "cbz" {
            bail!("Input must be an image folder, .zip, .cbz, .rar, or .cbr file.");
        }
        let file = File::open(input)?;
        let mut archive = ZipArchive::new(file)?;
        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            if file.is_dir() {
                continue;
            }
            let name = file.name().replace('\\', "/");
            let Some(suffix) = lower_extension(Path::new(&name)) else {
                continue;
            };
            if !IMAGE_EXTENSIONS.contains(&suffix.as_str()) {
                continue;
            }
            let mut data = Vec::with_capacity(file.size() as usize);
            file.read_to_end(&mut data)?;
            pages.push(PageInput { name, suffix, data });
        }
    } else {
        bail!("Input must be an image folder, .zip, .cbz, .rar, or .cbr file.");
    }
    pages.sort_by(|a, b| natord::compare(&a.name.to_lowercase(), &b.name.to_lowercase()));
    if pages.is_empty() {
        bail!("No supported image pages were found.");
    }
    Ok(pages)
}

fn read_maf_pages(input: &Path) -> Result<Vec<PageInput>> {
    let header = read_maf_header(input)?;
    let index = read_maf_index(input)?;
    let page_values = index["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    let mut file = File::open(input)?;
    let file_size = file.metadata()?.len();
    let mut total_chunk_bytes = 0_u64;
    for (i, page) in page_values.iter().enumerate() {
        let (role, chunk) = select_maf_page_chunk(page)
            .ok_or_else(|| anyhow!("ページに使用可能な画像チャンクがありません: {}", i + 1))?;
        let size = chunk["size"]
            .as_u64()
            .ok_or_else(|| anyhow!("missing size: page {} {}", i + 1, role))?;
        if size > MAX_MAF_PAGE_CHUNK_SIZE {
            bail!(
                "MAFページチャンクが大きすぎます: page {} {} size={} bytes",
                i + 1,
                role,
                size
            );
        }
        total_chunk_bytes = total_chunk_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow!("MAFページチャンク合計サイズがオーバーフローしました"))?;
        if total_chunk_bytes > MAX_MAF_UPGRADE_INPUT_BYTES {
            bail!(
                "MAFアップグレード入力が大きすぎます: {total_chunk_bytes} bytes。分割して変換してください。"
            );
        }
    }
    let mut pages = Vec::with_capacity(page_values.len());

    for (i, page) in page_values.iter().enumerate() {
        let (role, chunk) = select_maf_page_chunk(page)
            .ok_or_else(|| anyhow!("ページに使用可能な画像チャンクがありません: {}", i + 1))?;
        let offset = chunk["offset"]
            .as_u64()
            .ok_or_else(|| anyhow!("missing offset: page {} {}", i + 1, role))?;
        let size = chunk["size"]
            .as_u64()
            .ok_or_else(|| anyhow!("missing size: page {} {}", i + 1, role))?;
        if offset.checked_add(size).is_none_or(|end| end > file_size) {
            bail!("Chunk range is outside file: page {} {}", i + 1, role);
        }
        let mut data = vec![0_u8; size as usize];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut data)?;
        let source_name = page["source_name"]
            .as_str()
            .map(|value| value.to_string())
            .unwrap_or_else(|| format!("p{:04}.{}", i + 1, maf_chunk_suffix(chunk)));
        pages.push(PageInput {
            name: source_name,
            suffix: maf_chunk_suffix(chunk),
            data,
        });
    }

    if header.page_count != pages.len() {
        bail!(
            "MAF page count mismatch: header={} index={}",
            header.page_count,
            pages.len()
        );
    }
    if pages.is_empty() {
        bail!("MAF内にページがありません: {}", input.display());
    }
    Ok(pages)
}

fn select_maf_page_chunk(page: &Value) -> Option<(&'static str, &Value)> {
    for role in ["full", "image", "preview", "thumbnail"] {
        let chunk = &page[role];
        if chunk.is_object() && chunk["offset"].is_number() && chunk["size"].is_number() {
            return Some((role, chunk));
        }
    }
    None
}

fn maf_chunk_suffix(chunk: &Value) -> String {
    chunk["codec"]
        .as_str()
        .map(|codec| match codec {
            "jpeg" => "jpg",
            other => other,
        })
        .unwrap_or("img")
        .to_string()
}

fn maf_needs_upgrade(path: &Path) -> Result<bool> {
    let index = read_maf_index(path)?;
    let pages = index["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    Ok(pages.iter().any(|page| {
        !page["image"].is_object()
            || page["full"].is_object()
            || page["preview"].is_object()
            || page["thumbnail"].is_object()
    }))
}

fn lower_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|v| v.to_str())
        .map(|v| v.to_ascii_lowercase())
}

fn is_archive_extension(extension: &str) -> bool {
    matches!(extension, "zip" | "cbz" | "rar" | "cbr")
}

fn should_try_archive_split(path: &Path) -> bool {
    let extension = lower_extension(path).unwrap_or_default();
    matches!(extension.as_str(), "rar" | "cbr") || archive_name_has_volume_range(path)
}

fn archive_name_has_volume_range(path: &Path) -> bool {
    let Some(name) = path.file_stem().and_then(|value| value.to_str()) else {
        return false;
    };
    let normalized = normalize_digits(name);
    let lower = normalized.to_ascii_lowercase();
    (lower.contains("vol") || lower.contains('v'))
        && lower.contains('-')
        && digit_runs(&normalized).len() >= 2
}

fn encode_page(
    page_input: &PageInput,
    index: usize,
    args: &EffectivePackArgs,
    preset_data: &Preset,
    guide: Option<&Value>,
) -> Result<EncodedPage> {
    let source_format = image::guess_format(&page_input.data)?;
    let reader = ImageReader::with_format(Cursor::new(&page_input.data), source_format);
    let decoded = reader.decode()?;
    let oriented = apply_exif_orientation(decoded, &page_input.data);
    let source_width = oriented.width();
    let source_height = oriented.height();
    let mut image = oriented.to_rgb8();

    let (output_width, output_height, resized) = resize_to_limit(
        image.width(),
        image.height(),
        args.max_width,
        args.max_height,
        args.resize_policy,
    );
    if resized {
        image = imageops::resize(
            &image,
            output_width,
            output_height,
            filter(args.resize_filter),
        );
        image = apply_sharpen(image, args.sharpen);
    }

    let variants = vec![EncodedVariant {
        role: "image",
        data: encode_image(
            &image,
            preset_data.image_quality,
            args.codec,
            args.encode_speed,
        )?,
        width: image.width(),
        height: image.height(),
        quality: preset_data.image_quality,
        chroma: if args.codec == OutputCodec::Avif {
            Some(preset_data.image_chroma)
        } else {
            None
        },
    }];

    let mut page = json!({
        "id": format!("p{:04}", index + 1),
        "index": index,
        "label": (index + 1).to_string(),
        "type": "page",
        "source_name": page_input.name,
        "source": {
            "width": source_width,
            "height": source_height,
            "format": page_input.suffix,
        },
        "resize": {
            "applied": resized,
            "policy": args.resize_policy,
            "max_width": args.max_width,
            "max_height": args.max_height,
            "filter": args.resize_filter,
            "sharpen": args.sharpen,
            "output_width": image.width(),
            "output_height": image.height(),
        }
    });

    for variant in &variants {
        let mut entry = json!({
            "codec": codec_name(args.codec),
            "offset": 0_u64,
            "size": variant.data.len(),
            "width": variant.width,
            "height": variant.height,
            "quality": variant.quality.round() as u32,
        });
        if variant.role == "image" && args.codec == OutputCodec::Avif {
            entry["bit_depth"] = json!(8);
            entry["chroma"] = json!(variant.chroma.unwrap_or(preset_data.image_chroma));
        }
        page[variant.role] = entry;
    }

    if let Some(guide) = guide {
        let mut guide = guide.clone();
        page["source"]["sha256"] = json!(sha256_hex(&page_input.data));
        page["image"]["sha256"] = json!(sha256_hex(&variants[0].data));
        guide["bound_image_sha256"] = page["image"]["sha256"].clone();
        page["guide"] = guide;
    }

    Ok(EncodedPage { page, variants })
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn apply_exif_orientation(image: DynamicImage, data: &[u8]) -> DynamicImage {
    match exif_orientation_value(data) {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

fn exif_orientation_value(data: &[u8]) -> u32 {
    let Ok(exif) = ExifReader::new().read_from_container(&mut Cursor::new(data)) else {
        return 1;
    };
    let Some(field) = exif.get_field(Tag::Orientation, In::PRIMARY) else {
        return 1;
    };
    field.value.get_uint(0).unwrap_or(1)
}

fn resize_to_limit(
    width: u32,
    height: u32,
    max_width: u32,
    max_height: u32,
    policy: ResizePolicy,
) -> (u32, u32, bool) {
    let scale = match policy {
        ResizePolicy::None => return (width, height, false),
        ResizePolicy::FitWidth => {
            if width <= max_width {
                return (width, height, false);
            }
            max_width as f64 / width as f64
        }
        ResizePolicy::FitHeight => {
            if height <= max_height {
                return (width, height, false);
            }
            max_height as f64 / height as f64
        }
        ResizePolicy::FitMax => {
            if width <= max_width && height <= max_height {
                return (width, height, false);
            }
            (max_width as f64 / width as f64).min(max_height as f64 / height as f64)
        }
    };
    (
        ((width as f64 * scale).floor() as u32).max(1),
        ((height as f64 * scale).floor() as u32).max(1),
        true,
    )
}

fn filter(resize_filter: ResizeFilter) -> FilterType {
    match resize_filter {
        ResizeFilter::Lanczos3 => FilterType::Lanczos3,
        ResizeFilter::Bicubic => FilterType::CatmullRom,
    }
}

fn apply_sharpen(image: RgbImage, sharpen: Sharpen) -> RgbImage {
    match sharpen {
        Sharpen::None => image,
        Sharpen::Light => imageops::unsharpen(&image, 0.8, 3),
        Sharpen::Medium => imageops::unsharpen(&image, 1.0, 2),
    }
}

fn encode_image(image: &RgbImage, quality: f32, codec: OutputCodec, speed: u8) -> Result<Vec<u8>> {
    match codec {
        OutputCodec::Avif => encode_avif(image, quality, speed),
        OutputCodec::Webp => encode_webp(image),
        OutputCodec::Jpeg => encode_jpeg(image, quality),
        OutputCodec::Png => encode_png(image),
    }
}

fn encode_avif(image: &RgbImage, quality: f32, speed: u8) -> Result<Vec<u8>> {
    let rgba: Vec<RGBA8> = image
        .pixels()
        .map(|p| RGBA8::new(p[0], p[1], p[2], 255))
        .collect();
    let img = Img::new(
        rgba.as_slice(),
        image.width() as usize,
        image.height() as usize,
    );
    let encoded = Encoder::new()
        .with_quality(quality)
        .with_speed(speed)
        .with_num_threads(Some(1))
        .encode_rgba(img)?;
    Ok(encoded.avif_file)
}

fn encode_webp(image: &RgbImage) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    WebPEncoder::new_lossless(&mut data).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgb8,
    )?;
    Ok(data)
}

fn encode_jpeg(image: &RgbImage, quality: f32) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    JpegEncoder::new_with_quality(&mut data, quality.round().clamp(1.0, 100.0) as u8).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgb8,
    )?;
    Ok(data)
}

fn encode_png(image: &RgbImage) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    PngEncoder::new(&mut data).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgb8,
    )?;
    Ok(data)
}

fn codec_name(codec: OutputCodec) -> &'static str {
    match codec {
        OutputCodec::Avif => "avif",
        OutputCodec::Webp => "webp",
        OutputCodec::Jpeg => "jpeg",
        OutputCodec::Png => "png",
    }
}

fn build_index(
    args: &EffectivePackArgs,
    preset_data: &Preset,
    input: &Path,
    pages: &[Value],
) -> Value {
    let mut index = json!({
        "format": "MAF",
        "version": "0.1",
        "mode": "resized_page",
        "tiling": false,
        "created_by": "mafpack-rs",
        "source": input.to_string_lossy(),
        "metadata": build_metadata(args, input),
        "page_count": pages.len(),
        "preset": {
            "name": preset_data.name,
            "resize": {
                "enabled": args.resize_policy != ResizePolicy::None,
                "max_width": args.max_width,
                "max_height": args.max_height,
                "policy": args.resize_policy,
                "filter": args.resize_filter,
                "sharpen": args.sharpen,
            },
            "image": {
                "codec": codec_name(args.codec),
                "quality": preset_data.image_quality.round() as u32,
                "bit_depth": if args.codec == OutputCodec::Avif { json!(8) } else { Value::Null },
                "chroma": if args.codec == OutputCodec::Avif { json!(preset_data.image_chroma) } else { Value::Null },
            }
        },
        "prefetch": {
            "forward_pages": 3,
            "backward_pages": 1,
            "max_memory_mb": 256,
        },
        "pages": pages,
    });
    if let Some(metadata) = &args.reading_route_metadata {
        index["extensions"] = json!({"comic_reading_route": "1.0"});
        index["reading_route"] = metadata.clone();
    }
    index
}

fn build_metadata(args: &EffectivePackArgs, input: &Path) -> Value {
    let fallback_title = input
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("Untitled");
    let source_metadata = args.source_metadata.as_ref();
    let title = args
        .title
        .as_deref()
        .or_else(|| source_metadata.and_then(|metadata| metadata["title"].as_str()))
        .unwrap_or(fallback_title);
    let author = args.author.clone().or_else(|| {
        source_metadata
            .and_then(|metadata| metadata["author"].as_str())
            .map(str::to_string)
    });
    let language = args.language.clone().or_else(|| {
        source_metadata
            .and_then(|metadata| metadata["language"].as_str())
            .map(str::to_string)
    });
    json!({
        "title": title,
        "author": author,
        "language": language,
        "reading_direction": args.reading_direction,
        "generator": {
            "name": "mafpack-rs",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

fn assign_offsets_and_indexes(
    args: &EffectivePackArgs,
    preset_data: &Preset,
    input: &Path,
    encoded_pages: &[EncodedPage],
) -> Result<(Header, Vec<u8>, Vec<u8>)> {
    let mut pages: Vec<Value> = encoded_pages.iter().map(|p| p.page.clone()).collect();
    let data_size: u64 = encoded_pages
        .iter()
        .flat_map(|p| p.variants.iter())
        .map(|v| v.data.len() as u64)
        .sum();
    let index_offset = HEADER_SIZE as u64;
    let mut data_offset = HEADER_SIZE as u64;
    let mut backup_index_offset = HEADER_SIZE as u64 + data_size;

    for _ in 0..20 {
        let mut cursor = data_offset;
        for (page, encoded_page) in pages.iter_mut().zip(encoded_pages) {
            for variant in &encoded_page.variants {
                page[variant.role]["offset"] = json!(cursor);
                cursor += variant.data.len() as u64;
            }
        }
        let index = build_index(args, preset_data, input, &pages);
        let index_data = serde_json::to_vec(&index)?;
        let next_data_offset = HEADER_SIZE as u64 + index_data.len() as u64;
        let next_backup_index_offset = next_data_offset + data_size;
        if next_data_offset == data_offset && next_backup_index_offset == backup_index_offset {
            let header = Header {
                format: "MAF".to_string(),
                version: "0.1".to_string(),
                header_size: HEADER_SIZE,
                index_offset,
                index_size: index_data.len() as u64,
                data_offset,
                backup_index_offset,
                backup_index_size: index_data.len() as u64,
                page_count: pages.len(),
            };
            return Ok((header, index_data.clone(), index_data));
        }
        data_offset = next_data_offset;
        backup_index_offset = next_backup_index_offset;
    }
    bail!("Could not stabilize MAF offsets.")
}

fn write_maf(
    output: &Path,
    header: &Header,
    index_data: &[u8],
    backup_index_data: &[u8],
    encoded_pages: &[EncodedPage],
) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    write_header(&mut temp, header)?;
    temp.write_all(index_data)?;
    for page in encoded_pages {
        for variant in &page.variants {
            temp.write_all(&variant.data)?;
        }
    }
    temp.write_all(backup_index_data)?;
    temp.persist(output)?;
    Ok(())
}

fn write_header<W: Write + Seek>(writer: &mut W, header: &Header) -> Result<()> {
    let payload = serde_json::to_vec(header)?;
    let capacity = HEADER_SIZE - MAGIC.len() - 4;
    if payload.len() > capacity {
        bail!("Header metadata is too large.");
    }
    writer.write_all(MAGIC)?;
    writer.write_all(&(payload.len() as u32).to_le_bytes())?;
    writer.write_all(&payload)?;
    let written = MAGIC.len() + 4 + payload.len();
    writer.write_all(&vec![0_u8; HEADER_SIZE - written])?;
    Ok(())
}

fn read_maf_header(path: &Path) -> Result<Header> {
    let mut file = File::open(path)?;
    let mut magic = vec![0_u8; MAGIC.len()];
    file.read_exact(&mut magic)?;
    if magic != MAGIC {
        bail!("Not a MAF v0.1 file.");
    }
    let mut len = [0_u8; 4];
    file.read_exact(&mut len)?;
    let size = u32::from_le_bytes(len) as usize;
    let capacity = HEADER_SIZE - MAGIC.len() - 4;
    if size > capacity {
        bail!("MAF header JSON is too large: {size} bytes");
    }
    let mut payload = vec![0_u8; size];
    file.read_exact(&mut payload)?;
    let header: Header = serde_json::from_slice(&payload)?;
    if header.header_size != HEADER_SIZE {
        bail!("Unsupported MAF header size: {}", header.header_size);
    }
    if header.index_size > MAX_INDEX_SIZE {
        bail!(
            "MAF index is too large: {} bytes (max {} bytes)",
            header.index_size,
            MAX_INDEX_SIZE
        );
    }
    if header.backup_index_size > MAX_INDEX_SIZE {
        bail!(
            "MAF backup index is too large: {} bytes (max {} bytes)",
            header.backup_index_size,
            MAX_INDEX_SIZE
        );
    }
    Ok(header)
}

fn read_maf_index(path: &Path) -> Result<Value> {
    let header = read_maf_header(path)?;
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let index_end = header
        .index_offset
        .checked_add(header.index_size)
        .ok_or_else(|| anyhow!("MAF index range overflow"))?;
    if index_end > file_size {
        bail!(
            "MAF index range is outside file: offset={} size={} file_size={}",
            header.index_offset,
            header.index_size,
            file_size
        );
    }
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut index_data = vec![0_u8; header.index_size as usize];
    file.read_exact(&mut index_data)?;
    Ok(serde_json::from_slice(&index_data)?)
}

fn validate_maf(path: &Path) -> Result<()> {
    let header = read_maf_header(path)?;
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let index_end = header
        .index_offset
        .checked_add(header.index_size)
        .ok_or_else(|| anyhow!("MAF index range overflow"))?;
    if index_end > file_size {
        bail!("Index range is outside file.");
    }
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut index_data = vec![0_u8; header.index_size as usize];
    file.read_exact(&mut index_data)?;
    let index: Value = serde_json::from_slice(&index_data)?;
    let pages = index["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    let has_reading_routes = index["extensions"]["comic_reading_route"].as_str() == Some("1.0");
    if has_reading_routes && !index["reading_route"].is_object() {
        bail!("comic_reading_route拡張にreading_routeメタデータがありません");
    }
    for page in pages {
        let role = "image";
        let chunk = &page[role];
        let offset = chunk["offset"]
            .as_u64()
            .ok_or_else(|| anyhow!("missing offset"))?;
        let size = chunk["size"]
            .as_u64()
            .ok_or_else(|| anyhow!("missing size"))? as usize;
        if offset
            .checked_add(size as u64)
            .is_none_or(|end| end > file_size)
        {
            bail!("Chunk range is outside file: {} {}", page["id"], role);
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0_u8; size];
        file.read_exact(&mut data)?;
        if let Some(expected) = chunk["sha256"].as_str() {
            let actual = sha256_hex(&data);
            if actual != expected {
                bail!("画像SHA-256が一致しません: {}", page["id"]);
            }
        } else if has_reading_routes {
            bail!("経路付きページに画像SHA-256がありません: {}", page["id"]);
        }
        if has_reading_routes {
            validate_page_guide(page)?;
        }
    }
    let backup_end = header
        .backup_index_offset
        .checked_add(header.backup_index_size)
        .ok_or_else(|| anyhow!("Backup index range overflow"))?;
    if backup_end > file_size {
        bail!("Backup index range is outside file.");
    }
    file.seek(SeekFrom::Start(header.backup_index_offset))?;
    let mut backup = vec![0_u8; header.backup_index_size as usize];
    file.read_exact(&mut backup)?;
    if backup != index_data {
        bail!("Backup index differs from primary index.");
    }
    Ok(())
}

fn validate_page_guide(page: &Value) -> Result<()> {
    let page_id = page["id"].as_str().unwrap_or("unknown");
    let guide = page["guide"]
        .as_object()
        .ok_or_else(|| anyhow!("経路付きページにguideがありません: {page_id}"))?;
    let image_sha = page["image"]["sha256"]
        .as_str()
        .ok_or_else(|| anyhow!("画像SHA-256がありません: {page_id}"))?;
    if guide.get("bound_image_sha256").and_then(Value::as_str) != Some(image_sha) {
        bail!("guideと画像SHA-256の結合が不正です: {page_id}");
    }
    let mode = guide
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("guide modeがありません: {page_id}"))?;
    if !matches!(mode, "guided" | "page" | "manual") {
        bail!("guide modeが不正です: {page_id} {mode}");
    }
    let steps = guide
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("guide stepsが配列ではありません: {page_id}"))?;
    if (mode == "guided") == steps.is_empty() {
        bail!("guide modeとsteps数が一致しません: {page_id}");
    }
    let mut step_ids = HashSet::new();
    for step in steps {
        let step_id = step["step_id"]
            .as_str()
            .ok_or_else(|| anyhow!("step_idがありません: {page_id}"))?;
        if !step_ids.insert(step_id) {
            bail!("step_idが重複しています: {page_id} {step_id}");
        }
        validate_normalized_array(&step["center_norm"], 2, page_id, "center_norm")?;
        validate_normalized_array(&step["source_bbox_norm"], 4, page_id, "source_bbox_norm")?;
        let bbox = step["source_bbox_norm"].as_array().unwrap();
        if bbox[0].as_f64().unwrap() >= bbox[2].as_f64().unwrap()
            || bbox[1].as_f64().unwrap() >= bbox[3].as_f64().unwrap()
        {
            bail!("source_bbox_normが不正です: {page_id} {step_id}");
        }
        let zoom = step["zoom_multiplier"]
            .as_f64()
            .ok_or_else(|| anyhow!("zoom_multiplierがありません: {page_id} {step_id}"))?;
        if !zoom.is_finite() || zoom <= 0.0 || zoom > 32.0 {
            bail!("zoom_multiplierが安全範囲外です: {page_id} {step_id}");
        }
        let segment_index = step["segment_index"]
            .as_u64()
            .ok_or_else(|| anyhow!("segment_indexがありません: {page_id} {step_id}"))?;
        let segment_count = step["segment_count"]
            .as_u64()
            .ok_or_else(|| anyhow!("segment_countがありません: {page_id} {step_id}"))?;
        if segment_index == 0 || segment_count == 0 || segment_index > segment_count {
            bail!("segment番号が不正です: {page_id} {step_id}");
        }
    }
    Ok(())
}

fn validate_normalized_array(
    value: &Value,
    expected_len: usize,
    page_id: &str,
    field: &str,
) -> Result<()> {
    let values = value
        .as_array()
        .ok_or_else(|| anyhow!("{field}が配列ではありません: {page_id}"))?;
    if values.len() != expected_len {
        bail!("{field}の要素数が不正です: {page_id}");
    }
    for item in values {
        let number = item
            .as_f64()
            .ok_or_else(|| anyhow!("{field}に数値以外があります: {page_id}"))?;
        if !number.is_finite() || !(0.0..=1.0).contains(&number) {
            bail!("{field}が正規化範囲外です: {page_id}");
        }
    }
    Ok(())
}

fn inspect(args: InspectArgs) -> Result<()> {
    let header = read_maf_header(&args.maf)?;
    let mut file = File::open(&args.maf)?;
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut index_data = vec![0_u8; header.index_size as usize];
    file.read_exact(&mut index_data)?;
    let index: Value = serde_json::from_slice(&index_data)?;
    if args.json {
        let value = json!({ "header": header, "index": index });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!("MAF v{}: {}", header.version, args.maf.display());
    println!("pages: {}", header.page_count);
    println!(
        "index: offset={} size={}",
        header.index_offset, header.index_size
    );
    println!(
        "backup_index: offset={} size={}",
        header.backup_index_offset, header.backup_index_size
    );
    if let Some(version) = index["extensions"]["comic_reading_route"].as_str() {
        let guided = index["pages"]
            .as_array()
            .map(|pages| {
                pages
                    .iter()
                    .filter(|page| page["guide"]["mode"] == "guided")
                    .count()
            })
            .unwrap_or(0);
        println!(
            "comic_reading_route: v{} guided={} fallback={}",
            version,
            guided,
            header.page_count.saturating_sub(guided)
        );
    }
    if let Some(pages) = index["pages"].as_array() {
        for page in pages.iter().take(args.limit) {
            println!(
                "{} {}x{} source={}x{} resized={}",
                page["id"].as_str().unwrap_or("unknown"),
                page["image"]["width"].as_u64().unwrap_or(0),
                page["image"]["height"].as_u64().unwrap_or(0),
                page["source"]["width"].as_u64().unwrap_or(0),
                page["source"]["height"].as_u64().unwrap_or(0),
                page["resize"]["applied"].as_bool().unwrap_or(false),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    #[test]
    fn resize_keeps_small_images() {
        assert_eq!(
            resize_to_limit(800, 1200, 1440, 4096, ResizePolicy::FitMax),
            (800, 1200, false)
        );
    }

    #[test]
    fn resize_fits_both_bounds() {
        assert_eq!(
            resize_to_limit(2400, 9000, 1440, 4096, ResizePolicy::FitMax),
            (1092, 4096, true)
        );
    }

    #[test]
    fn natural_order_is_used() {
        let mut values = vec!["page10.png", "page2.png", "page1.png"];
        values.sort_by(|a, b| natord::compare(&a.to_lowercase(), &b.to_lowercase()));
        assert_eq!(values, vec!["page1.png", "page2.png", "page10.png"]);
    }

    #[test]
    fn reading_route_is_bound_to_encoded_page() -> Result<()> {
        let image = RgbImage::from_pixel(100, 200, Rgb([255, 255, 255]));
        let mut cursor = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
        let input = PageInput {
            name: "001.png".to_string(),
            suffix: "png".to_string(),
            data: cursor.into_inner(),
        };
        let args = EffectivePackArgs {
            input: PathBuf::from("book.zip"),
            output: PathBuf::from("book.maf"),
            preset_name: PresetName::MangaStandardResized,
            max_width: 100,
            max_height: 200,
            resize_policy: ResizePolicy::FitMax,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::None,
            validate: true,
            quiet: true,
            threads: None,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Png,
            title: None,
            author: None,
            language: Some("ja".to_string()),
            reading_direction: ReadingDirection::Rtl,
            reading_route: ReadingRouteOptions {
                enabled: true,
                engine_root: PathBuf::from(DEFAULT_COMIC_READING_ROOT),
                python: PathBuf::from("python"),
                speech: ReadingRouteSpeech::Heuristic,
                batch_size: 1,
            },
            reading_route_metadata: Some(json!({
                "schema_version": "1.0",
                "reading_direction": "rtl"
            })),
            source_metadata: None,
            progress_log: None,
        };
        let guide = json!({
            "schema_version": "1.0",
            "mode": "guided",
            "reason": "regular_panel_layout",
            "steps": [{
                "step_id": "p0001_s001",
                "unit_id": "unit_1",
                "panel_order": 1,
                "segment_index": 1,
                "segment_count": 1,
                "unit_type": "panel",
                "source_bbox_norm": [0.1, 0.1, 0.9, 0.9],
                "center_norm": [0.5, 0.5],
                "zoom_multiplier": 3.2,
                "confidence": 0.9,
                "reason": "base_reading_zoom"
            }]
        });
        let preset_data = preset(args.preset_name);
        let encoded = encode_page(&input, 0, &args, &preset_data, Some(&guide))?;
        let image_sha = encoded.page["image"]["sha256"].as_str().unwrap();
        assert_eq!(image_sha.len(), 64);
        assert_eq!(
            encoded.page["guide"]["bound_image_sha256"],
            encoded.page["image"]["sha256"]
        );
        validate_page_guide(&encoded.page)?;
        let index = build_index(&args, &preset_data, &args.input, &[encoded.page]);
        assert_eq!(index["extensions"]["comic_reading_route"], "1.0");
        assert_eq!(index["reading_route"]["schema_version"], "1.0");
        Ok(())
    }

    #[test]
    fn pack_and_validate_zip_smoke() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let zip_path = temp.path().join("book.zip");
        let maf_path = temp.path().join("book.maf");
        {
            let file = File::create(&zip_path)?;
            let mut zip = ZipWriter::new(file);
            for (name, size) in [("page2.png", (80, 120)), ("page1.png", (220, 420))] {
                let image = RgbImage::from_pixel(size.0, size.1, Rgb([255, 255, 255]));
                let mut cursor = Cursor::new(Vec::new());
                DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
                zip.start_file(name, SimpleFileOptions::default())?;
                zip.write_all(&cursor.into_inner())?;
            }
            zip.finish()?;
        }

        let args = EffectivePackArgs {
            input: zip_path,
            output: maf_path.clone(),
            preset_name: PresetName::MangaStandardResized,
            max_width: 160,
            max_height: 400,
            resize_policy: ResizePolicy::FitMax,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::None,
            validate: true,
            quiet: true,
            threads: None,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Avif,
            title: Some("Test Book".to_string()),
            author: None,
            language: Some("ja".to_string()),
            reading_direction: ReadingDirection::Rtl,
            reading_route: ReadingRouteOptions {
                enabled: false,
                engine_root: PathBuf::from(DEFAULT_COMIC_READING_ROOT),
                python: PathBuf::from("python"),
                speech: ReadingRouteSpeech::Heuristic,
                batch_size: 1,
            },
            reading_route_metadata: None,
            source_metadata: None,
            progress_log: None,
        };
        pack(args)?;
        validate_maf(&maf_path)?;
        let header = read_maf_header(&maf_path)?;
        let mut file = File::open(&maf_path)?;
        file.seek(SeekFrom::Start(header.index_offset))?;
        let mut index_data = vec![0_u8; header.index_size as usize];
        file.read_exact(&mut index_data)?;
        let index: Value = serde_json::from_slice(&index_data)?;

        assert_eq!(index["page_count"], 2);
        assert_eq!(index["metadata"]["title"], "Test Book");
        assert_eq!(index["metadata"]["language"], "ja");
        assert_eq!(index["metadata"]["reading_direction"], "rtl");
        assert_eq!(index["pages"][0]["source_name"], "page1.png");
        assert_eq!(index["pages"][0]["image"]["width"], 160);
        assert_eq!(index["pages"][1]["image"]["width"], 80);
        assert!(index["pages"][0]["thumbnail"].is_null());
        assert!(index["pages"][0]["preview"].is_null());
        assert!(index["pages"][0]["full"].is_null());
        assert_eq!(index["pages"][1]["resize"]["applied"], false);
        Ok(())
    }

    #[test]
    fn routes_can_be_added_without_changing_image_chunks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("plain.maf");
        let routed = temp.path().join("plain.routed.maf");
        let image = RgbImage::from_pixel(48, 72, Rgb([12, 34, 56]));
        let mut cursor = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
        let png = cursor.into_inner();
        let args = EffectivePackArgs {
            input: PathBuf::from("source.zip"),
            output: source.clone(),
            preset_name: PresetName::MangaStandardResized,
            max_width: 1440,
            max_height: 4096,
            resize_policy: ResizePolicy::None,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::None,
            validate: true,
            quiet: true,
            threads: None,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Png,
            title: Some("Route Test".to_string()),
            author: None,
            language: Some("ja".to_string()),
            reading_direction: ReadingDirection::Rtl,
            reading_route: ReadingRouteOptions {
                enabled: false,
                engine_root: PathBuf::from(DEFAULT_COMIC_READING_ROOT),
                python: PathBuf::from("python"),
                speech: ReadingRouteSpeech::Auto,
                batch_size: 1,
            },
            reading_route_metadata: None,
            source_metadata: None,
            progress_log: None,
        };
        let page_input = PageInput {
            name: "001.png".to_string(),
            suffix: "png".to_string(),
            data: png,
        };
        let preset_data = preset(args.preset_name);
        let encoded = encode_page(&page_input, 0, &args, &preset_data, None)?;
        let (header, primary, backup) = assign_offsets_and_indexes(
            &args,
            &preset_data,
            &args.input,
            std::slice::from_ref(&encoded),
        )?;
        write_maf(&source, &header, &primary, &backup, &[encoded])?;

        let mut index = read_maf_index(&source)?;
        let original_chunks = read_current_maf_image_chunks(&source, &index)?;
        let sha = sha256_hex(&original_chunks[0]);
        index["extensions"] = json!({"comic_reading_route": "1.0"});
        index["reading_route"] = json!({
            "schema_version": "1.0",
            "reading_direction": "rtl",
            "model_versions": {
                "horizontal_sweep": "horizontal_sweep_production_panel_fusion_v2"
            }
        });
        index["pages"][0]["image"]["sha256"] = json!(sha);
        index["pages"][0]["guide"] = json!({
            "schema_version": "1.0",
            "mode": "page",
            "reason": "fewer_than_two_reliable_panels",
            "coordinate_source": {"width": 48, "height": 72, "orientation_applied": true},
            "quality": {"panel_count": 1, "panel_confidence": 1.0, "order_confidence": null, "requires_review": true, "warnings": []},
            "steps": [],
            "bound_image_sha256": sha
        });
        write_maf_with_preserved_images(&routed, index, &original_chunks)?;
        validate_maf(&routed)?;
        let routed_chunks = read_current_maf_image_chunks(&routed, &read_maf_index(&routed)?)?;
        assert_eq!(original_chunks, routed_chunks);
        assert!(!maf_has_reading_routes(&source)?);
        assert!(maf_has_reading_routes(&routed)?);
        Ok(())
    }

    #[test]
    fn avif_maf_chunks_are_passed_to_inference_without_rust_decode() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let image = RgbImage::from_pixel(32, 48, Rgb([90, 100, 110]));
        let avif = encode_image(&image, 38.0, OutputCodec::Avif, DEFAULT_AVIF_SPEED)?;
        let pages = vec![PageInput {
            name: "00001.jpg".to_string(),
            suffix: "avif".to_string(),
            data: avif.clone(),
        }];
        prepare_inference_pages(&pages, temp.path())?;
        assert_eq!(fs::read(temp.path().join("p00001.avif"))?, avif);
        Ok(())
    }

    #[test]
    fn legacy_maf_is_upgraded_to_single_image_chunk() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let legacy_path = temp.path().join("legacy.maf");
        let upgraded_path = temp.path().join("legacy.updated.maf");
        let image = RgbImage::from_pixel(64, 96, Rgb([20, 40, 60]));
        let mut cursor = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
        let png_data = cursor.into_inner();

        let legacy_args = EffectivePackArgs {
            input: legacy_path.clone(),
            output: legacy_path.clone(),
            preset_name: PresetName::MangaStandardResized,
            max_width: 160,
            max_height: 400,
            resize_policy: ResizePolicy::FitMax,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::None,
            validate: false,
            quiet: true,
            threads: None,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Png,
            title: Some("Legacy Book".to_string()),
            author: Some("Old Author".to_string()),
            language: Some("ja".to_string()),
            reading_direction: ReadingDirection::Rtl,
            reading_route: ReadingRouteOptions {
                enabled: false,
                engine_root: PathBuf::from(DEFAULT_COMIC_READING_ROOT),
                python: PathBuf::from("python"),
                speech: ReadingRouteSpeech::Heuristic,
                batch_size: 1,
            },
            reading_route_metadata: None,
            source_metadata: None,
            progress_log: None,
        };
        let page = json!({
            "id": "p0001",
            "index": 0,
            "label": "1",
            "type": "page",
            "source_name": "001.png",
            "source": {
                "width": 64,
                "height": 96,
                "format": "png"
            },
            "resize": {
                "applied": false,
                "policy": ResizePolicy::FitMax,
                "max_width": 160,
                "max_height": 400,
                "filter": ResizeFilter::Lanczos3,
                "sharpen": Sharpen::None,
                "output_width": 64,
                "output_height": 96
            },
            "full": {
                "codec": "png",
                "offset": 0_u64,
                "size": png_data.len(),
                "width": 64,
                "height": 96,
                "quality": 100
            }
        });
        let legacy_page = EncodedPage {
            page,
            variants: vec![EncodedVariant {
                role: "full",
                data: png_data,
                width: 64,
                height: 96,
                quality: 100.0,
                chroma: None,
            }],
        };
        let legacy_pages = vec![legacy_page];
        let preset_data = preset(PresetName::MangaStandardResized);
        let (header, index_data, backup_index_data) =
            assign_offsets_and_indexes(&legacy_args, &preset_data, &legacy_path, &legacy_pages)?;
        write_maf(
            &legacy_path,
            &header,
            &index_data,
            &backup_index_data,
            &legacy_pages,
        )?;
        assert!(maf_needs_upgrade(&legacy_path)?);

        let mut upgrade_args = legacy_args.clone();
        upgrade_args.input = legacy_path.clone();
        upgrade_args.output = upgraded_path.clone();
        upgrade_args.validate = true;
        upgrade_args.source_metadata = Some(read_maf_index(&legacy_path)?["metadata"].clone());
        upgrade_maf(upgrade_args)?;
        validate_maf(&upgraded_path)?;
        let upgraded = read_maf_index(&upgraded_path)?;
        assert!(upgraded["pages"][0]["image"].is_object());
        assert!(upgraded["pages"][0]["full"].is_null());
        assert!(upgraded["pages"][0]["preview"].is_null());
        assert!(upgraded["pages"][0]["thumbnail"].is_null());
        assert_eq!(upgraded["metadata"]["title"], "Legacy Book");
        assert!(!maf_needs_upgrade(&upgraded_path)?);
        Ok(())
    }

    #[test]
    fn corrupt_maf_header_is_rejected_before_large_allocation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let maf_path = temp.path().join("corrupt.maf");
        let mut file = File::create(&maf_path)?;
        file.write_all(MAGIC)?;
        file.write_all(&(u32::MAX).to_le_bytes())?;
        file.write_all(&[0_u8; 16])?;
        assert!(read_maf_header(&maf_path).is_err());
        assert!(maf_needs_upgrade(&maf_path).is_err());
        Ok(())
    }

    #[test]
    fn huge_maf_index_is_rejected_before_large_allocation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let maf_path = temp.path().join("huge-index.maf");
        let header = Header {
            format: "MAF".to_string(),
            version: "0.1".to_string(),
            header_size: HEADER_SIZE,
            index_offset: HEADER_SIZE as u64,
            index_size: MAX_INDEX_SIZE + 1,
            data_offset: HEADER_SIZE as u64,
            backup_index_offset: HEADER_SIZE as u64,
            backup_index_size: 2,
            page_count: 0,
        };
        let mut file = File::create(&maf_path)?;
        write_header(&mut file, &header)?;
        assert!(read_maf_header(&maf_path).is_err());
        assert!(maf_needs_upgrade(&maf_path).is_err());
        Ok(())
    }

    #[test]
    fn archive_with_volume_range_is_split_by_volume_folders() -> Result<()> {
        if find_7z_exe().is_none() {
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let zip_path = temp.path().join("Sample vol 01-02.zip");
        {
            let file = File::create(&zip_path)?;
            let mut zip = ZipWriter::new(file);
            for (folder, color) in [("Sample v01", [255, 0, 0]), ("Sample v02", [0, 0, 255])] {
                let image = RgbImage::from_pixel(40, 60, Rgb(color));
                let mut cursor = Cursor::new(Vec::new());
                DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
                zip.start_file(
                    format!("{folder}/page001.png"),
                    SimpleFileOptions::default(),
                )?;
                zip.write_all(&cursor.into_inner())?;
            }
            zip.finish()?;
        }

        let options = BatchOptions {
            root: temp.path().to_path_buf(),
            preset_name: PresetName::MangaStandardResized,
            max_width: 160,
            max_height: 400,
            resize_policy: ResizePolicy::FitMax,
            resize_filter: ResizeFilter::Lanczos3,
            sharpen: Sharpen::None,
            validate: true,
            delete_sources: false,
            overwrite: true,
            encode_speed: DEFAULT_AVIF_SPEED,
            codec: OutputCodec::Jpeg,
            title: None,
            author: None,
            language: Some("ja".to_string()),
            reading_direction: ReadingDirection::Rtl,
            reading_route: ReadingRouteOptions {
                enabled: false,
                engine_root: PathBuf::from(DEFAULT_COMIC_READING_ROOT),
                python: PathBuf::from("python"),
                speech: ReadingRouteSpeech::Heuristic,
                batch_size: 1,
            },
        };
        let source = BatchSource {
            input: zip_path.clone(),
            output: zip_path.with_extension("maf"),
            source_kind: SourceKind::Archive,
        };
        let (sender, _receiver) = mpsc::channel();
        let outputs = convert_batch_source(&options, &source, sender)?;
        assert_eq!(outputs.len(), 2);
        assert!(
            outputs
                .iter()
                .any(|path| path.ends_with("Sample vol 01-02/v01.maf"))
        );
        assert!(
            outputs
                .iter()
                .any(|path| path.ends_with("Sample vol 01-02/v02.maf"))
        );
        for output in outputs {
            validate_maf(&output)?;
        }
        Ok(())
    }
}

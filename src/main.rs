use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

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
use tempfile::NamedTempFile;
use walkdir::WalkDir;
use zip::ZipArchive;

const MAGIC: &[u8] = b"MAF0.1\n\0";
const HEADER_SIZE: usize = 4096;
const DEFAULT_AVIF_SPEED: u8 = 10;
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "tif", "tiff", "avif"];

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
}

#[derive(Subcommand)]
enum Command {
    Pack(PackArgs),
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

#[derive(Clone)]
struct Preset {
    name: &'static str,
    max_width: u32,
    max_height: u32,
    full_quality: f32,
    full_chroma: &'static str,
    preview_width: u32,
    preview_quality: f32,
    thumbnail_width: u32,
    thumbnail_quality: f32,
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
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Pack(args)) => pack(to_effective_from_pack(args)?)?,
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
        viewport: egui::ViewportBuilder::default().with_inner_size([780.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "MAF Pack GUI",
        options,
        Box::new(|_cc| Ok(Box::<GuiApp>::default())),
    )
    .map_err(|err| anyhow!("GUI failed: {err}"))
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
                        self.log.push(format!("変換対象: {} 件", total));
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
    let sources = match collect_batch_sources(&options.root) {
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

        if source.output.exists() && !options.overwrite {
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

        let result = convert_batch_source(&options, &source);
        match result {
            Ok(()) => {
                if options.delete_sources {
                    if let Err(error) = delete_batch_source(&source) {
                        let _ = sender.send(WorkerMessage::Failed {
                            input: source.input.clone(),
                            error: format!("変換は成功しましたが削除に失敗しました: {error}"),
                        });
                        continue;
                    }
                }
                let _ = sender.send(WorkerMessage::Done {
                    input: source.input,
                    output: source.output,
                });
            }
            Err(error) => {
                let _ = sender.send(WorkerMessage::Failed {
                    input: source.input,
                    error: error.to_string(),
                });
            }
        }
    }
    let _ = sender.send(WorkerMessage::Finished);
}

fn collect_batch_sources(root: &Path) -> Result<Vec<BatchSource>> {
    if !root.is_dir() {
        bail!("対象フォルダが存在しません: {}", root.display());
    }

    let mut sources = Vec::new();
    let mut image_dirs = HashSet::new();

    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if entry.file_type().is_file() {
            let Some(extension) = lower_extension(path) else {
                continue;
            };
            if extension == "zip" || extension == "cbz" {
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

fn convert_batch_source(options: &BatchOptions, source: &BatchSource) -> Result<()> {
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
    })
}

fn delete_batch_source(source: &BatchSource) -> Result<()> {
    match source.source_kind {
        SourceKind::Archive => fs::remove_file(&source.input)
            .with_context(|| format!("ファイルを削除できません: {}", source.input.display())),
        SourceKind::ImageFolder => fs::remove_dir_all(&source.input)
            .with_context(|| format!("フォルダを削除できません: {}", source.input.display())),
    }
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
    })
}

fn preset(name: PresetName) -> Preset {
    match name {
        PresetName::MangaStandardResized => Preset {
            name: "manga_standard_resized",
            max_width: 1440,
            max_height: 4096,
            full_quality: 38.0,
            full_chroma: "yuv420",
            preview_width: 720,
            preview_quality: 45.0,
            thumbnail_width: 240,
            thumbnail_quality: 50.0,
        },
        PresetName::MangaLineArtResized => Preset {
            name: "manga_line_art_resized",
            max_width: 1440,
            max_height: 4096,
            full_quality: 32.0,
            full_chroma: "yuv444",
            preview_width: 720,
            preview_quality: 42.0,
            thumbnail_width: 240,
            thumbnail_quality: 50.0,
        },
        PresetName::WebtoonResized => Preset {
            name: "webtoon_resized",
            max_width: 1440,
            max_height: 8192,
            full_quality: 36.0,
            full_chroma: "yuv420",
            preview_width: 720,
            preview_quality: 45.0,
            thumbnail_width: 240,
            thumbnail_quality: 52.0,
        },
    }
}

fn pack(args: EffectivePackArgs) -> Result<()> {
    if let Some(threads) = args.threads {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .context("failed to configure rayon thread pool")?;
    }

    let input = fs::canonicalize(&args.input).with_context(|| {
        format!(
            "input does not exist or is not readable: {}",
            args.input.display()
        )
    })?;
    let output = args.output.clone();
    let pages = read_input_pages(&input)?;
    let preset_data = preset(args.preset_name);
    let total = pages.len();

    let encoded_results: Vec<Result<EncodedPage>> = pages
        .par_iter()
        .enumerate()
        .map(|(index, page_input)| {
            if !args.quiet {
                eprintln!("[{}/{}] {}", index + 1, total, page_input.name);
            }
            encode_page(page_input, index, &args, &preset_data)
                .with_context(|| format!("failed to encode {}", page_input.name))
        })
        .collect();
    let encoded_pages: Vec<EncodedPage> = encoded_results.into_iter().collect::<Result<_>>()?;

    let (header, index_data, backup_index_data) =
        assign_offsets_and_indexes(&args, &preset_data, &input, &encoded_pages)?;
    write_maf(
        &output,
        &header,
        &index_data,
        &backup_index_data,
        &encoded_pages,
    )?;
    if args.validate {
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
    Ok(())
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
        if ext != "zip" && ext != "cbz" {
            bail!("Input must be an image folder, .zip, or .cbz file.");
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
        bail!("Input must be an image folder, .zip, or .cbz file.");
    }
    pages.sort_by(|a, b| natord::compare(&a.name.to_lowercase(), &b.name.to_lowercase()));
    if pages.is_empty() {
        bail!("No supported image pages were found.");
    }
    Ok(pages)
}

fn lower_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|v| v.to_str())
        .map(|v| v.to_ascii_lowercase())
}

fn encode_page(
    page_input: &PageInput,
    index: usize,
    args: &EffectivePackArgs,
    preset_data: &Preset,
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

    let (mut preview_image, preview_resized) =
        resize_by_width_no_upscale(&image, preset_data.preview_width, args.resize_filter);
    if preview_resized {
        preview_image = apply_sharpen(preview_image, args.sharpen);
    }
    let (mut thumbnail_image, thumbnail_resized) =
        resize_by_width_no_upscale(&image, preset_data.thumbnail_width, args.resize_filter);
    if thumbnail_resized {
        thumbnail_image = apply_sharpen(thumbnail_image, args.sharpen);
    }

    let variants = vec![
        EncodedVariant {
            role: "thumbnail",
            data: encode_image(
                &thumbnail_image,
                preset_data.thumbnail_quality,
                args.codec,
                args.encode_speed,
            )?,
            width: thumbnail_image.width(),
            height: thumbnail_image.height(),
            quality: preset_data.thumbnail_quality,
            chroma: None,
        },
        EncodedVariant {
            role: "preview",
            data: encode_image(
                &preview_image,
                preset_data.preview_quality,
                args.codec,
                args.encode_speed,
            )?,
            width: preview_image.width(),
            height: preview_image.height(),
            quality: preset_data.preview_quality,
            chroma: None,
        },
        EncodedVariant {
            role: "full",
            data: encode_image(
                &image,
                preset_data.full_quality,
                args.codec,
                args.encode_speed,
            )?,
            width: image.width(),
            height: image.height(),
            quality: preset_data.full_quality,
            chroma: if args.codec == OutputCodec::Avif {
                Some(preset_data.full_chroma)
            } else {
                None
            },
        },
    ];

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
        if variant.role == "full" && args.codec == OutputCodec::Avif {
            entry["bit_depth"] = json!(8);
            entry["chroma"] = json!(variant.chroma.unwrap_or(preset_data.full_chroma));
        }
        page[variant.role] = entry;
    }

    Ok(EncodedPage { page, variants })
}

fn apply_exif_orientation(image: DynamicImage, data: &[u8]) -> DynamicImage {
    let Ok(exif) = ExifReader::new().read_from_container(&mut Cursor::new(data)) else {
        return image;
    };
    let Some(field) = exif.get_field(Tag::Orientation, In::PRIMARY) else {
        return image;
    };
    match field.value.get_uint(0).unwrap_or(1) {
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

fn resize_by_width_no_upscale(
    image: &RgbImage,
    target_width: u32,
    resize_filter: ResizeFilter,
) -> (RgbImage, bool) {
    if image.width() <= target_width {
        return (image.clone(), false);
    }
    let scale = target_width as f64 / image.width() as f64;
    let target_height = ((image.height() as f64 * scale).floor() as u32).max(1);
    (
        imageops::resize(image, target_width, target_height, filter(resize_filter)),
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
    json!({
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
            "full": {
                "codec": codec_name(args.codec),
                "quality": preset_data.full_quality.round() as u32,
                "bit_depth": if args.codec == OutputCodec::Avif { json!(8) } else { Value::Null },
                "chroma": if args.codec == OutputCodec::Avif { json!(preset_data.full_chroma) } else { Value::Null },
            },
            "preview": {
                "codec": codec_name(args.codec),
                "width": preset_data.preview_width,
                "quality": preset_data.preview_quality.round() as u32,
            },
            "thumbnail": {
                "codec": codec_name(args.codec),
                "width": preset_data.thumbnail_width,
                "quality": preset_data.thumbnail_quality.round() as u32,
            }
        },
        "prefetch": {
            "forward_pages": 3,
            "backward_pages": 1,
            "preview_first": true,
            "max_memory_mb": 256,
        },
        "pages": pages,
    })
}

fn build_metadata(args: &EffectivePackArgs, input: &Path) -> Value {
    let fallback_title = input
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("Untitled");
    json!({
        "title": args.title.as_deref().unwrap_or(fallback_title),
        "author": args.author,
        "language": args.language,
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
    let mut payload = vec![0_u8; size];
    file.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

fn validate_maf(path: &Path) -> Result<()> {
    let header = read_maf_header(path)?;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut index_data = vec![0_u8; header.index_size as usize];
    file.read_exact(&mut index_data)?;
    let index: Value = serde_json::from_slice(&index_data)?;
    let pages = index["pages"]
        .as_array()
        .ok_or_else(|| anyhow!("index pages is not an array"))?;
    for page in pages {
        for role in ["thumbnail", "preview", "full"] {
            let chunk = &page[role];
            let offset = chunk["offset"]
                .as_u64()
                .ok_or_else(|| anyhow!("missing offset"))?;
            let size = chunk["size"]
                .as_u64()
                .ok_or_else(|| anyhow!("missing size"))? as usize;
            let file_size = file.metadata()?.len();
            if offset
                .checked_add(size as u64)
                .is_none_or(|end| end > file_size)
            {
                bail!("Chunk range is outside file: {} {}", page["id"], role);
            }
            file.seek(SeekFrom::Start(offset))?;
            let mut data = vec![0_u8; size];
            file.read_exact(&mut data)?;
        }
    }
    file.seek(SeekFrom::Start(header.backup_index_offset))?;
    let mut backup = vec![0_u8; header.backup_index_size as usize];
    file.read_exact(&mut backup)?;
    if backup != index_data {
        bail!("Backup index differs from primary index.");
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
    if let Some(pages) = index["pages"].as_array() {
        for page in pages.iter().take(args.limit) {
            println!(
                "{} {}x{} source={}x{} resized={}",
                page["id"].as_str().unwrap_or("unknown"),
                page["full"]["width"].as_u64().unwrap_or(0),
                page["full"]["height"].as_u64().unwrap_or(0),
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
        assert_eq!(index["pages"][0]["full"]["width"], 160);
        assert_eq!(index["pages"][1]["full"]["width"], 80);
        assert_eq!(index["pages"][1]["resize"]["applied"], false);
        Ok(())
    }
}

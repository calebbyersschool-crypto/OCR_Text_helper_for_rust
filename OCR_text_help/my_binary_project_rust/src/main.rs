mod tts;
use tts::{TtsPlayer, find_local_voices};

use arboard::Clipboard;
use directories::ProjectDirs;
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;
use screenshots::Screen;

// --- APP MODE ENUM ---
#[derive(Default, PartialEq, Clone)]
pub enum AppMode {
    #[default]
    Normal,
    Snipping {
        start_pos: Option<egui::Pos2>,
        current_pos: Option<egui::Pos2>,
    },
}

// --- SETTINGS PERSISTENCE ---
#[derive(Serialize, Deserialize, Clone)]
struct AppSettings {
    voice: String, 
    speed: f32,
    highlight_color: String,
    auto_advance: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            voice: String::new(), 
            speed: 1.0, 
            highlight_color: "Orange".to_string(),
            auto_advance: true,
        }
    }
}

// --- UNIFIED APP STATE ---
struct OcrReaderApp {
    mode: AppMode,
    ocr_result: String,
    settings: AppSettings,
    settings_path: PathBuf,
    font_size: f32,
    always_on_top: bool,
    status_text: String,
    clipboard_rx: Receiver<String>,
    
    // Sentence Tracking
    sentences: Vec<String>,
    current_sentence_index: usize,
    is_paused: bool,

    // Piper TTS Engine
    tts_player: TtsPlayer,
    available_voices: Vec<String>,
    selected_voice_idx: usize,
    volume: f32,
}

impl OcrReaderApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings_path = if let Some(proj_dirs) = ProjectDirs::from("com", "YourName", "OCRReader") {
            let config_dir = proj_dirs.config_dir();
            fs::create_dir_all(config_dir).unwrap_or_default();
            config_dir.join("settings.json")
        } else {
            PathBuf::from("settings.json")
        };

        let mut settings: AppSettings = if settings_path.exists() {
            File::open(&settings_path)
                .map(|f| serde_json::from_reader(f).unwrap_or_default())
                .unwrap_or_default()
        } else {
            AppSettings::default()
        };

        let voices = find_local_voices();
        
        let mut selected_voice_idx = 0;
        if let Some(pos) = voices.iter().position(|v| v == &settings.voice) {
            selected_voice_idx = pos;
        } else if !voices.is_empty() {
            settings.voice = voices[0].clone();
        }

        let (tx, rx) = mpsc::channel();
        let ctx_clone = cc.egui_ctx.clone();
        
        // Clipboard background daemon thread
        thread::spawn(move || {
            let mut clipboard = Clipboard::new().unwrap_or_else(|_| {
                std::process::exit(1);
            });
            let mut last_text = String::new();
            loop {
                if let Ok(current_text) = clipboard.get_text() {
                    let trimmed = current_text.trim().to_string();
                    if !trimmed.is_empty() && trimmed != last_text {
                        last_text = trimmed.clone();
                        let _ = tx.send(trimmed);
                        ctx_clone.request_repaint();
                    }
                }
                thread::sleep(Duration::from_millis(500));
            }
        });

        Self {
            mode: AppMode::Normal,
            ocr_result: String::new(),
            settings,
            settings_path,
            font_size: 28.0,
            always_on_top: true,
            status_text: "Ready - Waiting for clipboard or screen capture...".to_string(),
            clipboard_rx: rx,
            sentences: Vec::new(),
            current_sentence_index: 0,
            is_paused: false,
            tts_player: TtsPlayer::default(),
            available_voices: voices,
            selected_voice_idx,
            volume: 1.0,
        }
    }

    fn save_settings(&self) {
        if let Ok(file) = File::create(&self.settings_path) {
            let _ = serde_json::to_writer_pretty(file, &self.settings);
        }
    }

    /// Takes raw text from Clipboard or OCR, splits it neatly into sentences, and updates state
    fn process_text(&mut self, text: String) {
        if text.is_empty() { return; }

        // Clean up text spacing and split roughly by sentence boundaries
        let cleaned = text.replace('\n', " ");
        let raw_sentences: Vec<&str> = cleaned.split_dominant_sentences();
        
        self.sentences = raw_sentences
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        self.current_sentence_index = 0;
        self.is_paused = false;

        // Auto-play first sentence if voice is available
        if !self.sentences.is_empty() {
            if let Some(selected_voice) = self.available_voices.get(self.selected_voice_idx) {
                self.tts_player.play(
                    &self.sentences[0],
                    selected_voice,
                    self.settings.speed,
                    self.volume,
                );
            }
        }
    }
}

// --- GUI RENDERING LOOP ---
impl eframe::App for OcrReaderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Process background clipboard inputs
        if let Ok(text) = self.clipboard_rx.try_recv() {
            self.status_text = "New clipboard text loaded!".to_string();
            self.process_text(text);
        }

        // --- AUTO ADVANCE LOGIC ---
        if self.settings.auto_advance && !self.is_paused && !self.sentences.is_empty() {
            // Check if current audio is done playing
            if !self.tts_player.is_speaking() { 
                if self.current_sentence_index < self.sentences.len() - 1 {
                    self.current_sentence_index += 1; // Move to next sentence
                    if let Some(selected_voice) = self.available_voices.get(self.selected_voice_idx) {
                        self.tts_player.play(
                            &self.sentences[self.current_sentence_index],
                            selected_voice,
                            self.settings.speed,
                            self.volume,
                        );
                    }
                }
            }
            // Force the UI to wake up and check the audio status every 100 milliseconds
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        // 2. Drive dynamic, real-time volume adjustment updates directly to our active sink
        self.tts_player.set_volume(self.volume);

        // 3. Keep application window layout level on top if toggled
        let window_level = if self.always_on_top {
            egui::viewport::WindowLevel::AlwaysOnTop
        } else {
            egui::viewport::WindowLevel::Normal
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(window_level));

        // 4. Clone the mode state to satisfy the borrow checker completely
        let current_mode = self.mode.clone();

        match current_mode {
            AppMode::Normal => {
                // --- MAIN APP WINDOW UI ---
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.heading("OCR Reader (Rust Edition)");
                    
                    ui.colored_label(egui::Color32::GREEN, &self.status_text);
                    
                    ui.add(egui::ProgressBar::new(if !self.sentences.is_empty() {
                        (self.current_sentence_index + 1) as f32 / self.sentences.len() as f32
                    } else {
                        0.0
                    }).show_percentage());

                    ui.separator();

                    // Main Display Screen
                    egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if self.sentences.is_empty() {
                                ui.label(egui::RichText::new("Copy text or click Screen Capture to begin reading...").size(self.font_size).color(egui::Color32::GRAY));
                            } else {
                                for (idx, sentence) in self.sentences.iter().enumerate() {
                                    let mut text_item = egui::RichText::new(format!("{} ", sentence)).size(self.font_size);
                                    
                                    if idx == self.current_sentence_index {
                                        let color = match self.settings.highlight_color.as_str() {
                                            "Cyan" => egui::Color32::from_rgb(0, 255, 255),
                                            "Lime" => egui::Color32::from_rgb(0, 255, 0),
                                            "Orange" => egui::Color32::from_rgb(255, 165, 0),
                                            "Pink" => egui::Color32::from_rgb(255, 192, 203),
                                            _ => egui::Color32::YELLOW,
                                        };
                                        text_item = text_item.background_color(color).color(egui::Color32::BLACK);
                                        
                                        let response = ui.label(text_item);
                                        response.scroll_to_me(Some(egui::Align::Center));
                                    } else {
                                        text_item = text_item.color(egui::Color32::WHITE);
                                        ui.label(text_item);
                                    }
                                }
                            }
                        });
                    });

                    ui.separator();

                    // Configuration Controls
                    ui.horizontal(|ui| {
                        ui.label("Speed:");
                        ui.add(egui::Slider::new(&mut self.settings.speed, 0.1..=2.0).step_by(0.05));

                        ui.label("Volume:");
                        ui.add(egui::Slider::new(&mut self.volume, 0.0..=1.5).step_by(0.1));

                        ui.label("Highlight:");
                        egui::ComboBox::from_id_source("color_box")
                            .selected_text(&self.settings.highlight_color)
                            .show_ui(ui, |ui| {
                                for color in &["Yellow", "Cyan", "Lime", "Orange", "Pink"] {
                                    ui.selectable_value(&mut self.settings.highlight_color, color.to_string(), *color);
                                }
                            });

                        ui.checkbox(&mut self.settings.auto_advance, "Auto-Advance");
                    });

                    // Piper Local Voice Selector Dropdown
                    ui.horizontal(|ui| {
                        ui.label("Piper Voice Model:");
                        egui::ComboBox::from_id_source("voice_box")
                            .selected_text(
                                self.available_voices
                                    .get(self.selected_voice_idx)
                                    .cloned()
                                    .unwrap_or_else(|| "No models found".to_string())
                            )
                            .width(320.0)
                            .show_ui(ui, |ui| {
                                if self.available_voices.is_empty() {
                                    ui.label("No .onnx files found in /models folder");
                                } else {
                                    for (i, voice_name) in self.available_voices.iter().enumerate() {
                                        if ui.selectable_label(self.selected_voice_idx == i, voice_name).clicked() {
                                            self.selected_voice_idx = i;
                                            self.settings.voice = voice_name.clone();
                                        }
                                    }
                                }
                            });
                    });

                    // Action buttons bar
                    ui.horizontal(|ui| {
                        if ui.button("A+").clicked() { self.font_size += 2.0; }
                        if ui.button("A-").clicked() { if self.font_size > 12.0 { self.font_size -= 2.0; } }
                        
                        let top_btn_text = if self.always_on_top { "Always Top: On" } else { "Always Top: Off" };
                        if ui.button(top_btn_text).clicked() { self.always_on_top = !self.always_on_top; }

                        if ui.button("Save Defaults").clicked() {
                            self.save_settings();
                            self.status_text = "Settings saved!".to_string();
                        }
                        
                        // The Native OCR Trigger Button!
                        if ui.button("Text Screenshot").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                            self.mode = AppMode::Snipping { start_pos: None, current_pos: None };
                        }
                    });

                    // Playback controls 
                    ui.horizontal(|ui| {
                        if ui.button(if self.is_paused { "▶ Resume" } else { "⏸ Pause" }).clicked() {
                            self.is_paused = !self.is_paused;
                            if self.is_paused {
                                self.tts_player.stop();
                            } else if !self.sentences.is_empty() {
                                if let Some(selected_voice) = self.available_voices.get(self.selected_voice_idx) {
                                    self.tts_player.play(
                                        &self.sentences[self.current_sentence_index],
                                        selected_voice,
                                        self.settings.speed,
                                        self.volume,
                                    );
                                }
                            }
                        }
                        
                        if ui.button("Skip").clicked() && !self.sentences.is_empty() {
                            if self.current_sentence_index < self.sentences.len() - 1 {
                                self.current_sentence_index += 1;
                                if let Some(selected_voice) = self.available_voices.get(self.selected_voice_idx) {
                                    self.tts_player.play(
                                        &self.sentences[self.current_sentence_index],
                                        selected_voice,
                                        self.settings.speed,
                                        self.volume,
                                    );
                                }
                            }
                        }
                        
                        if ui.button("Restart").clicked() {
                            self.current_sentence_index = 0;
                            if !self.sentences.is_empty() {
                                self.is_paused = false;
                                if let Some(selected_voice) = self.available_voices.get(self.selected_voice_idx) {
                                    self.tts_player.play(
                                        &self.sentences[0],
                                        selected_voice,
                                        self.settings.speed,
                                        self.volume,
                                    );
                                }
                            }
                        }
                        
                        if ui.button("🗑Clear").clicked() {
                            self.tts_player.stop();
                            self.sentences.clear();
                            self.current_sentence_index = 0;
                        }
                    });
                });
            }

            AppMode::Snipping { start_pos, current_pos } => {
                let mut tmp_start = start_pos;
                let mut tmp_current = current_pos;
                let mut ocr_text_to_process = None;
                let mut should_exit_snipping = false;

                // --- SCREEN OVERLAY DRAWING LOGIC ---
                egui::CentralPanel::default()
                    .frame(egui::Frame::none().fill(egui::Color32::from_black_alpha(140)))
                    .show(ctx, |ui| {
                        let response = ui.allocate_response(ui.available_size(), egui::Sense::click_and_drag());

                        if response.drag_started() {
                            tmp_start = response.interact_pointer_pos();
                        }
                        if response.dragged() {
                            tmp_current = response.interact_pointer_pos();
                        }

                        if let (Some(start), Some(curr)) = (tmp_start, tmp_current) {
                            let rect = egui::Rect::from_two_pos(start, curr);
                            let painter = ui.painter();
                            
                            painter.rect_stroke(rect, 0.0, egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(0, 191, 255)));
                            painter.rect_filled(rect, 0.0, egui::Color32::from_white_alpha(20));
                        }

                        if response.drag_stopped() {
                            if let (Some(start), Some(curr)) = (tmp_start, tmp_current) {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
                                
                                let rect = egui::Rect::from_two_pos(start, curr);
                                ocr_text_to_process = perform_ocr_on_rect(ctx, rect);
                            }
                            should_exit_snipping = true;
                        }
                    });
            
                // 5. Update state changes back to `self` safely
                if should_exit_snipping {
                    self.mode = AppMode::Normal;
                } else {
                    self.mode = AppMode::Snipping { start_pos: tmp_start, current_pos: tmp_current };
                }

                if let Some(extracted_text) = ocr_text_to_process {
                    self.ocr_result = extracted_text.clone();
                    self.status_text = "Screen OCR text processed!".to_string();
                    self.process_text(extracted_text);
                }
            }
        }
    }
}

// --- HELPER STRIP TEXT EXTENSION TRAIT ---
trait SentenceSplitter {
    fn split_dominant_sentences(&self) -> Vec<&str>;
}
impl SentenceSplitter for str {
    fn split_dominant_sentences(&self) -> Vec<&str> {
        self.split_inclusive(|c| c == '.' || c == '!' || c == '?').collect()
    }
}

// --- NATIVE DESKTOP CAPTURE & WINDOWS OCR CALL ---
fn perform_ocr_on_rect(ctx: &egui::Context, rect: egui::Rect) -> Option<String> {
    let scale = ctx.pixels_per_point();
    let x = (rect.min.x * scale) as i32;
    let y = (rect.min.y * scale) as i32;
    let width = (rect.width() * scale) as u32;
    let height = (rect.height() * scale) as u32;

    if width < 5 || height < 5 { return None; }

    if let Ok(screen) = Screen::from_point(x, y) {
        if let Ok(image) = screen.capture_area(x, y, width, height) {
            let temp_path = "temp_ocr_capture.png";
            if image.save(temp_path).is_ok() {
                if let Ok(text) = win_ocr::ocr(temp_path) {
                    let _ = std::fs::remove_file(temp_path);
                    return Some(text.trim().to_string());
                }
                let _ = std::fs::remove_file(temp_path);
            }
        }
    }
    None
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([940.0, 720.0])
            .with_transparent(true), // <--- ADD THIS LINE!
        ..Default::default()
    };
    eframe::run_native(
        "OCR Reader",
        options,
        Box::new(|cc| Box::new(OcrReaderApp::new(cc))),
    )
}
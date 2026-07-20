use std::fs;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use rodio::{Decoder, OutputStream, Sink};

// Represents our current playback state
struct Playback {
    temp_wav: String,
    sink: Option<Sink>, // None while generating WAV, Some(sink) once playing
}

#[derive(Default)]
pub struct TtsPlayer {
    active_playback: Arc<Mutex<Option<Playback>>>,
}

impl TtsPlayer {
    /// Plays the text using a local Piper model. Runs asynchronously on a background thread.
    pub fn play(&self, text: &str, model_name: &str, speed: f32, volume: f32) {
        // Stop any currently playing audio first
        self.stop();

        // 1. Generate a unique temp file name immediately on the main thread
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let temp_wav = format!("temp_output_{}.wav", timestamp);

        // 2. Lock playback state as ACTIVE immediately to prevent the UI from skipping
        {
            let mut lock = self.active_playback.lock().unwrap();
            *lock = Some(Playback {
                temp_wav: temp_wav.clone(),
                sink: None,
            });
        }

        let active_playback = self.active_playback.clone();
        let text = text.to_string();
        let model_name = model_name.to_string();
        let temp_wav_clone = temp_wav.clone();

        std::thread::spawn(move || {
            let model_path = PathBuf::from("models").join(format!("{}.onnx", model_name));
            let piper_bin = get_piper_executable();

            let length_scale = format!("{:.2}", 1.0 / speed);
            let volume_str = format!("{:.2}", volume);

            // 3. Spawn Piper. Note: stderr is now Stdio::inherit() so we can see crashes in console!
            let mut child = match Command::new(piper_bin)
                .arg("-m")
                .arg(&model_path)
                .arg("-f")
                .arg(&temp_wav_clone)
                .arg("--length-scale")
                .arg(&length_scale)
                .arg("--volume")
                .arg(&volume_str)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit()) 
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("[TTS] Failed to spawn Piper executable: {}", e);
                    // Clear state so UI doesn't hang forever
                    let mut lock = active_playback.lock().unwrap();
                    if let Some(ref active) = *lock {
                        if active.temp_wav == temp_wav_clone {
                            *lock = None;
                        }
                    }
                    return;
                }
            };

            // 4. Feed text to Piper's stdin
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }

            // 5. Wait for Piper to finish writing
            let success = match child.wait() {
                Ok(status) => status.success(),
                Err(_) => false,
            };

            if success {
                // 6. Play the WAV file using Rodio
                if let Ok((_stream, stream_handle)) = OutputStream::try_default() {
                    if let Ok(sink) = Sink::try_new(&stream_handle) {
                        if let Ok(file) = File::open(&temp_wav_clone) {
                            let reader = BufReader::new(file);
                            if let Ok(source) = Decoder::new(reader) {
                                sink.append(source);

                                // Register the active Sink globally
                                {
                                    let mut lock = active_playback.lock().unwrap();
                                    if let Some(ref mut active) = *lock {
                                        if active.temp_wav == temp_wav_clone {
                                            active.sink = Some(sink);
                                        }
                                    }
                                }

                                // Block background thread until audio finishes
                                loop {
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                    let lock = active_playback.lock().unwrap();
                                    
                                    if let Some(ref active) = *lock {
                                        if active.temp_wav == temp_wav_clone {
                                            if let Some(ref current_sink) = active.sink {
                                                if current_sink.empty() {
                                                    break;
                                                }
                                            } else {
                                                break;
                                            }
                                        } else {
                                            break; // Overridden by a newer play() call
                                        }
                                    } else {
                                        break; // Stopped externally
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                eprintln!("[TTS] Piper returned a non-zero exit code.");
            }

            // 7. Clean up global state if we are still the active sentence
            {
                let mut lock = active_playback.lock().unwrap();
                if let Some(ref active) = *lock {
                    if active.temp_wav == temp_wav_clone {
                        *lock = None; 
                    }
                }
            }

            // 8. Safe file deletion
            let _ = std::fs::remove_file(&temp_wav_clone);
        });
    }

    /// Stops the currently playing audio instantly
    pub fn stop(&self) {
        let mut lock = self.active_playback.lock().unwrap();
        if let Some(active) = lock.take() {
            if let Some(sink) = active.sink {
                sink.stop();
            }
        }
    }

    /// Changes the volume of the currently playing audio in real-time
    pub fn set_volume(&self, volume: f32) {
        let lock = self.active_playback.lock().unwrap();
        if let Some(ref active) = *lock {
            if let Some(ref sink) = active.sink {
                sink.set_volume(volume);
            }
        }
    }

    /// Helper to check if TTS is currently speaking or generating
    pub fn is_speaking(&self) -> bool {
        self.active_playback.lock().unwrap().is_some()
    }
}

/// Automatically looks for Piper in your local folder or system PATH
fn get_piper_executable() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        if Path::new("./piper/piper.exe").exists() {
            "./piper/piper.exe"
        } else {
            "piper"
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if Path::new("./piper/piper").exists() {
            "./piper/piper"
        } else {
            "piper"
        }
    }
}

/// Scans the "models" directory to find available local .onnx voices
pub fn find_local_voices() -> Vec<String> {
    let mut voices = Vec::new();
    if let Ok(entries) = fs::read_dir("models") {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("onnx") {
                if let Some(name) = path.file_stem().and_then(|s| s.to_str()) {
                    voices.push(name.to_string());
                }
            }
        }
    }
    voices
}
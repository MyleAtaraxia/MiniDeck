use super::driver;
use super::protocol::DEVICE_ID;
use crate::shared::DEVICES;

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use chrono::Local;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OledIdleMode {
	Cycle = 0,
	Clock = 1,
	Stats = 2,
	Media = 3,
	Profile = 4,
}

impl OledIdleMode {
	pub fn from_str(s: &str) -> Self {
		match s.trim().to_ascii_lowercase().as_str() {
			"clock" => Self::Clock,
			"stats" => Self::Stats,
			"media" => Self::Media,
			"profile" => Self::Profile,
			_ => Self::Cycle,
		}
	}

	fn from_u8(v: u8) -> Self {
		match v {
			1 => Self::Clock,
			2 => Self::Stats,
			3 => Self::Media,
			4 => Self::Profile,
			_ => Self::Cycle,
		}
	}
}

static IDLE_MODE: AtomicU8 = AtomicU8::new(OledIdleMode::Cycle as u8);
static MODE_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

const IDLE_DELAY: Duration = Duration::from_secs(3);
const CYCLE_INTERVAL_SECS: u64 = 6;

pub fn set_oled_idle_mode(mode: &str) {
	IDLE_MODE.store(OledIdleMode::from_str(mode) as u8, Ordering::Relaxed);
	MODE_NOTIFY.notify_one();
}

fn current_mode() -> OledIdleMode {
	OledIdleMode::from_u8(IDLE_MODE.load(Ordering::Relaxed))
}

fn truncate_ascii(text: &str, max_len: usize) -> String {
	let cleaned: String = text
		.chars()
		.map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { ' ' })
		.collect();
	let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
	if trimmed.len() <= max_len {
		trimmed
	} else if max_len > 3 {
		format!("{}...", &trimmed[..max_len - 3])
	} else {
		trimmed[..max_len].to_owned()
	}
}

#[derive(Clone, Debug, Default)]
struct MediaInfo {
	title: String,
	artist: String,
	playing: bool,
}

#[cfg(windows)]
fn query_windows_media() -> Option<MediaInfo> {
	use windows::Media::Control::{GlobalSystemMediaTransportControlsSessionManager, GlobalSystemMediaTransportControlsSessionPlaybackStatus};

	let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?.join().ok()?;
	let session = manager.GetCurrentSession().ok()?;
	let playback = session.GetPlaybackInfo().ok()?;
	let status = playback.PlaybackStatus().ok()?;
	let playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
	let paused = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused;
	if !playing && !paused {
		return None;
	}

	let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
	let title = props.Title().ok().map(|s| s.to_string()).unwrap_or_default();
	let artist = props.Artist().ok().map(|s| s.to_string()).unwrap_or_default();
	if title.trim().is_empty() {
		return None;
	}
	Some(MediaInfo { title, artist, playing })
}

#[cfg(not(windows))]
fn query_windows_media() -> Option<MediaInfo> {
	None
}

async fn current_profile_name() -> String {
	if !DEVICES.contains_key(DEVICE_ID) {
		return "Default".to_owned();
	}
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	locks
		.device_stores
		.get_selected_profile(DEVICE_ID)
		.map(|s| s.to_owned())
		.unwrap_or_else(|_| "Default".to_owned())
}

fn format_clock(profile: &str, bank: &str) -> (String, String, Option<u8>) {
	let now = Local::now();
	let time = now.format("%H:%M").to_string();
	let date = now.format("%a, %b %d").to_string();
	let prof = truncate_ascii(profile, 8);
	(format!("{time}  {prof} [{bank}]"), date, None)
}

fn format_stats(sys: &mut System) -> (String, String, Option<u8>) {
	sys.refresh_cpu_usage();
	sys.refresh_memory();
	let cpu = sys.global_cpu_usage().clamp(0.0, 100.0).round() as u8;
	let total_mem = sys.total_memory().max(1);
	let used_mem = sys.used_memory().min(total_mem);
	let ram_pct = ((used_mem as f64 / total_mem as f64) * 100.0).round().clamp(0.0, 100.0) as u8;
	let used_gb = used_mem as f64 / (1024.0 * 1024.0 * 1024.0);
	let total_gb = total_mem as f64 / (1024.0 * 1024.0 * 1024.0);
	let bar = ((cpu as u32 * 127) / 100).min(127) as u8;
	(
		format!("CPU {:>2}%  RAM {:>2}%", cpu, ram_pct),
		format!("MEM {:.1}/{:.0} GB", used_gb, total_gb),
		Some(bar),
	)
}

fn format_media(media: Option<&MediaInfo>) -> (String, String, Option<u8>) {
	match media {
		Some(info) => {
			let prefix = if info.playing { ">" } else { "||" };
			let title = truncate_ascii(&info.title, 17);
			let artist = if info.artist.trim().is_empty() {
				"Now Playing".to_owned()
			} else {
				truncate_ascii(&info.artist, 20)
			};
			(format!("{prefix} {title}"), artist, None)
		}
		None => ("Now Playing".to_owned(), "Nothing playing".to_owned(), None),
	}
}

pub fn init_idle_oled() {
	let initial_mode = crate::store::get_settings().value.oled_idle_mode;
	set_oled_idle_mode(&initial_mode);

	tokio::spawn(async {
		let mut sys = System::new_with_specifics(
			RefreshKind::nothing()
				.with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
				.with_memory(MemoryRefreshKind::nothing().with_ram()),
		);
		sys.refresh_cpu_usage();

		let mut tick: u64 = 0;
		let mut cached_media: Option<MediaInfo> = None;
		let mut force_refresh = false;

		loop {
			tokio::select! {
				_ = tokio::time::sleep(Duration::from_secs(1)) => {
					tick = tick.wrapping_add(1);
				}
				_ = MODE_NOTIFY.notified() => {
					force_refresh = true;
				}
			}

			let Some((bank, idle_elapsed)) = driver::idle_snapshot().await else {
				continue;
			};
			if !force_refresh && idle_elapsed < IDLE_DELAY {
				continue;
			}
			force_refresh = false;

			let mode = current_mode();
			if matches!(mode, OledIdleMode::Media | OledIdleMode::Cycle) && (tick % 2 == 0 || cached_media.is_none()) {
				cached_media = tokio::task::spawn_blocking(query_windows_media).await.ok().flatten();
			}

			let effective_mode = match mode {
				OledIdleMode::Cycle => {
					let slides: &[OledIdleMode] = if cached_media.is_some() {
						&[OledIdleMode::Clock, OledIdleMode::Stats, OledIdleMode::Media]
					} else {
						&[OledIdleMode::Clock, OledIdleMode::Stats]
					};
					let idx = ((tick / CYCLE_INTERVAL_SECS) as usize) % slides.len();
					slides[idx]
				}
				other => other,
			};

			let (line1, line2, progress) = match effective_mode {
				OledIdleMode::Clock => {
					let profile = current_profile_name().await;
					format_clock(&profile, bank.as_str())
				}
				OledIdleMode::Stats => format_stats(&mut sys),
				OledIdleMode::Media => format_media(cached_media.as_ref()),
				OledIdleMode::Profile | OledIdleMode::Cycle => {
					let profile = current_profile_name().await;
					("MiniDeck".to_owned(), truncate_ascii(&profile, 20), None)
				}
			};

			driver::update_idle_oled(line1, line2, progress).await;
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parse_and_truncate_helpers() {
		assert_eq!(OledIdleMode::from_str("clock"), OledIdleMode::Clock);
		assert_eq!(OledIdleMode::from_str("STATS"), OledIdleMode::Stats);
		assert_eq!(OledIdleMode::from_str("media"), OledIdleMode::Media);
		assert_eq!(OledIdleMode::from_str("profile"), OledIdleMode::Profile);
		assert_eq!(OledIdleMode::from_str("unknown"), OledIdleMode::Cycle);
		assert_eq!(truncate_ascii("Hello   World", 15), "Hello World");
		assert_eq!(truncate_ascii("A very long track name", 12), "A very lo...");
	}
}

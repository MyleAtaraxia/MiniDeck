pub mod instances;
pub mod plugins;
pub mod profiles;
pub mod property_inspector;
pub mod settings;

use crate::shared::{CATEGORIES, Category, DEVICES, DeviceInfo};

use std::collections::HashMap;

use font_loader::system_fonts;
use tauri::{Emitter, Manager, command};

#[derive(Debug, serde_with::SerializeDisplay, serde::Deserialize)]
pub struct Error {
	pub description: String,
}

impl std::fmt::Display for Error {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}", self.description)
	}
}
impl std::error::Error for Error {}

impl Error {
	fn new(description: String) -> Self {
		log::error!("{}", description);
		Self { description }
	}
}

impl From<serde_json::Error> for Error {
	fn from(error: serde_json::Error) -> Self {
		Self::new(error.to_string())
	}
}

impl From<std::io::Error> for Error {
	fn from(error: std::io::Error) -> Self {
		Self::new(error.to_string())
	}
}

impl From<anyhow::Error> for Error {
	fn from(error: anyhow::Error) -> Self {
		Self::new(error.to_string())
	}
}

#[command]
pub async fn restart(app: tauri::AppHandle) {
	crate::shared::restart(&app);
}

#[command]
pub async fn get_devices() -> dashmap::DashMap<String, DeviceInfo> {
	DEVICES.clone()
}

pub async fn update_devices() {
	let app = crate::APP_HANDLE.get().unwrap();
	let _ = app.get_webview_window("main").unwrap().emit("devices", DEVICES.clone());
}

#[command]
pub async fn get_port_base() -> u16 {
	*crate::plugins::PORT_BASE
}

#[command]
pub async fn get_categories() -> HashMap<String, Category> {
	CATEGORIES.read().await.clone()
}

#[command]
pub async fn get_localisations(locale: &str) -> Result<HashMap<String, serde_json::Value>, Error> {
	let mut localisations: HashMap<String, serde_json::Value> = HashMap::new();

	let mut entries = match tokio::fs::read_dir(&crate::shared::config_dir().join("plugins")).await {
		Ok(entries) => entries,
		Err(error) => return Err(anyhow::Error::from(error).into()),
	};

	while let Ok(Some(entry)) = entries.next_entry().await {
		if let Ok(Some(path)) = crate::plugins::resolve_plugin_entry(&entry.path()) {
			let Ok(locale) = tokio::fs::read(path.join(format!("{locale}.json"))).await else { continue };
			let Ok(locale): Result<serde_json::Value, _> = serde_json::from_slice(&locale) else {
				continue;
			};
			localisations.insert(path.file_name().unwrap().to_str().unwrap().to_owned(), locale);
		}
	}

	Ok(localisations)
}

#[command]
pub async fn get_applications() -> Vec<String> {
	crate::application_watcher::APPLICATIONS.read().await.clone()
}

#[command]
pub fn set_application_manager_open(open: bool) {
	crate::application_watcher::APPLICATION_MANAGER_OPEN.store(open, std::sync::atomic::Ordering::Relaxed);
}

#[command]
pub async fn get_application_profiles() -> crate::application_watcher::ApplicationProfiles {
	crate::application_watcher::APPLICATION_PROFILES.read().await.value.clone()
}

#[command]
pub async fn set_application_profiles(value: crate::application_watcher::ApplicationProfiles) -> Result<(), Error> {
	let mut store = crate::application_watcher::APPLICATION_PROFILES.write().await;
	store.value = value;
	Ok(store.save()?)
}

#[command]
pub fn get_fonts() -> Vec<String> {
	system_fonts::query_all()
}

#[command]
pub async fn get_minilab3_status() -> crate::minilab3::MiniLab3Status {
	crate::minilab3::get_status().await
}

#[command]
pub async fn set_minilab3_paused(paused: bool) -> crate::minilab3::MiniLab3Status {
	crate::minilab3::set_paused(paused).await
}

#[command]
pub fn set_pad_velocity_threshold(threshold: u8) {
	crate::minilab3::set_pad_velocity_threshold(threshold);
}

#[command]
pub fn set_pad_velocity_override(position: u8, threshold: Option<u8>) {
	crate::minilab3::driver::set_pad_velocity_override(position, threshold);
}

#[command]
pub async fn set_fader_binding(device: String, profile: String, position: u8, binding: Option<crate::shared::FaderBinding>) -> Result<(), Error> {
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let Some(dev) = DEVICES.get(&device) else {
		return Err(Error::new(format!("device {device} not found")));
	};
	let store = locks.profile_stores.get_profile_store_mut(&dev, &profile).await?;
	let Some(slot) = store.value.faders.get_mut(position as usize) else {
		return Err(Error::new(format!("fader position {position} out of bounds")));
	};
	*slot = binding;
	store.save()?;
	drop(locks);
	crate::minilab3::faders::on_binding_changed(position).await;
	Ok(())
}

#[command]
pub async fn get_audio_sessions() -> Result<Vec<String>, Error> {
	let sessions = tokio::task::spawn_blocking(crate::minilab3::audio::list_audio_sessions)
		.await
		.map_err(|e| Error::new(e.to_string()))??;
	Ok(sessions)
}

#[command]
pub async fn get_audio_overview() -> crate::minilab3::faders::AudioOverview {
	crate::minilab3::faders::get_audio_overview().await
}

#[command]
pub async fn set_fader_value(device: String, position: u8, percent: u8) {
	crate::minilab3::faders::set_fader_percent(&device, position, percent).await;
}

#[command]
pub async fn get_global_piano_keys(device: String) -> Result<Vec<Option<crate::shared::ActionInstance>>, Error> {
	Ok(crate::minilab3::piano::get_global_keys(&device).await?)
}

#[command]
pub async fn set_global_piano_key(device: String, position: u8, action: crate::shared::Action) -> Result<Option<crate::shared::ActionInstance>, Error> {
	Ok(crate::minilab3::piano::set_global_key(&device, position, action).await?)
}

#[command]
pub async fn remove_global_piano_key(device: String, position: u8) -> Result<(), Error> {
	Ok(crate::minilab3::piano::remove_global_key(&device, position).await?)
}

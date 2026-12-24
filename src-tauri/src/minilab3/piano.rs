use super::driver;
use crate::events::outbound::{send_to_plugin, will_appear};
use crate::shared::{Action, ActionContext, ActionInstance, DEVICES, config_dir};
use crate::store::{NotProfile, Store};

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

pub const PIANO_KEY_COUNT: usize = 25;
pub const GLOBAL_PIANO_PROFILE: &str = "__global_piano";

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GlobalPianoKeys(pub Vec<Option<ActionInstance>>);

impl NotProfile for GlobalPianoKeys {}

static GLOBAL_STORES: LazyLock<RwLock<HashMap<String, Store<GlobalPianoKeys>>>> = LazyLock::new(|| RwLock::new(HashMap::new()));

#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyDownTarget {
	ProfileOverride(String),
	Global,
}

static KEY_DOWN_TARGETS: LazyLock<DashMap<(String, u8), KeyDownTarget>> = LazyLock::new(DashMap::new);

#[derive(Serialize)]
struct Coordinates {
	row: u8,
	column: u8,
}

#[derive(Serialize)]
#[allow(non_snake_case)]
struct PianoKeyPayload {
	settings: serde_json::Value,
	coordinates: Coordinates,
	controller: &'static str,
	state: u16,
	isInMultiAction: bool,
}

#[derive(Serialize)]
struct KeyEvent {
	event: &'static str,
	action: String,
	context: ActionContext,
	device: String,
	payload: PianoKeyPayload,
}

fn build_key_event(event: &'static str, instance: &ActionInstance) -> KeyEvent {
	let columns = DEVICES.get(&instance.context.device).map(|d| d.columns.max(1)).unwrap_or(8);
	KeyEvent {
		event,
		action: instance.action.uuid.clone(),
		context: instance.context.clone(),
		device: instance.context.device.clone(),
		payload: PianoKeyPayload {
			settings: instance.settings.clone(),
			coordinates: Coordinates {
				row: instance.context.position / columns,
				column: instance.context.position % columns,
			},
			controller: "Keypad",
			state: instance.current_state,
			isInMultiAction: instance.context.index != 0,
		},
	}
}

pub fn resolve_key<'a>(
	profile_keys: &'a [Option<ActionInstance>],
	global_keys: &'a [Option<ActionInstance>],
	key_idx: usize,
) -> Option<(&'a ActionInstance, bool)> {
	if let Some(instance) = profile_keys.get(key_idx).and_then(|s| s.as_ref()) {
		Some((instance, true))
	} else {
		global_keys.get(key_idx).and_then(|s| s.as_ref()).map(|instance| (instance, false))
	}
}

fn action_label(instance: &ActionInstance) -> String {
	let state = instance.states.get(instance.current_state as usize);
	let label = state
		.and_then(|s| s.text_override.as_deref())
		.filter(|s| !s.trim().is_empty())
		.or_else(|| state.map(|s| s.text.as_str()).filter(|s| !s.trim().is_empty()))
		.or_else(|| (!instance.action.name.trim().is_empty()).then_some(instance.action.name.as_str()))
		.unwrap_or("Action");
	label.trim().replace('\n', " ")
}

fn ensure_global_store<'a>(stores: &'a mut HashMap<String, Store<GlobalPianoKeys>>, device_id: &str) -> Result<&'a mut Store<GlobalPianoKeys>> {
	if !stores.contains_key(device_id) {
		let dir = config_dir().join("profiles").join(device_id);
		let mut store = Store::new(GLOBAL_PIANO_PROFILE, &dir, GlobalPianoKeys(vec![None; PIANO_KEY_COUNT]))
			.with_context(|| format!("Failed to load global piano store for {device_id}"))?;
		store.value.0.resize(PIANO_KEY_COUNT, None);
		stores.insert(device_id.to_owned(), store);
	}
	Ok(stores.get_mut(device_id).unwrap())
}

async fn emit_appear(instance: &ActionInstance) {
	if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
		let _ = will_appear::will_appear(instance).await;
	} else if let Some(children) = &instance.children {
		for child in children {
			let _ = will_appear::will_appear(child).await;
		}
	}
}

async fn emit_disappear(instance: &ActionInstance) {
	if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
		let _ = will_appear::will_disappear(instance, false).await;
	} else if let Some(children) = &instance.children {
		for child in children {
			let _ = will_appear::will_disappear(child, false).await;
		}
	}
}

pub async fn get_global_keys(device_id: &str) -> Result<Vec<Option<ActionInstance>>> {
	let mut stores = GLOBAL_STORES.write().await;
	let store = ensure_global_store(&mut stores, device_id)?;
	Ok(store.value.0.clone())
}

pub async fn get_global_instance(context: &ActionContext) -> Option<ActionInstance> {
	if context.profile != GLOBAL_PIANO_PROFILE {
		return None;
	}
	let mut stores = GLOBAL_STORES.write().await;
	let store = ensure_global_store(&mut stores, &context.device).ok()?;
	let instance = store.value.0.get(context.position as usize)?.as_ref()?;
	if context.index == 0 {
		Some(instance.clone())
	} else {
		instance.children.as_ref()?.get((context.index - 1) as usize).cloned()
	}
}

pub async fn set_global_instance_settings(context: &ActionContext, settings: serde_json::Value) -> Result<Option<ActionInstance>> {
	if context.profile != GLOBAL_PIANO_PROFILE {
		return Ok(None);
	}
	let mut stores = GLOBAL_STORES.write().await;
	let store = ensure_global_store(&mut stores, &context.device)?;
	let Some(slot) = store.value.0.get_mut(context.position as usize) else {
		return Ok(None);
	};
	let Some(instance) = slot.as_mut() else {
		return Ok(None);
	};
	let target = if context.index == 0 {
		instance
	} else if let Some(child) = instance.children.as_mut().and_then(|c| c.get_mut((context.index - 1) as usize)) {
		child
	} else {
		return Ok(None);
	};
	target.settings = settings;
	let updated = target.clone();
	store.save()?;
	Ok(Some(updated))
}

async fn is_position_overridden(device_id: &str, position: u8) -> bool {
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let Some(device) = DEVICES.get(device_id) else {
		return false;
	};
	let Ok(selected) = locks.device_stores.get_selected_profile(device_id) else {
		return false;
	};
	let Ok(store) = locks.profile_stores.get_profile_store(&device, &selected) else {
		return false;
	};
	store.value.piano_keys.get(position as usize).is_some_and(Option::is_some)
}

pub async fn set_global_key(device_id: &str, position: u8, action: Action) -> Result<Option<ActionInstance>> {
	if position as usize >= PIANO_KEY_COUNT {
		bail!("piano key position {position} out of bounds (0..{PIANO_KEY_COUNT})");
	}
	if !action.controllers.iter().any(|c| c == "Keypad") {
		return Ok(None);
	}

	let instance = ActionInstance {
		context: ActionContext {
			device: device_id.to_owned(),
			profile: GLOBAL_PIANO_PROFILE.to_owned(),
			controller: "Keypad".to_owned(),
			position,
			index: 0,
		},
		states: action.states.clone(),
		current_state: 0,
		settings: serde_json::Value::Object(serde_json::Map::new()),
		children: if matches!(action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
			Some(vec![])
		} else {
			None
		},
		pad_force: None,
		action,
	};

	let old = {
		let mut stores = GLOBAL_STORES.write().await;
		let store = ensure_global_store(&mut stores, device_id)?;
		let previous = store.value.0[position as usize].replace(instance.clone());
		store.save()?;
		previous
	};

	if !is_position_overridden(device_id, position).await {
		if let Some(prev) = old {
			emit_disappear(&prev).await;
		}
		if DEVICES.contains_key(device_id) {
			emit_appear(&instance).await;
		}
	}

	Ok(Some(instance))
}

pub async fn remove_global_key(device_id: &str, position: u8) -> Result<()> {
	if position as usize >= PIANO_KEY_COUNT {
		bail!("piano key position {position} out of bounds (0..{PIANO_KEY_COUNT})");
	}

	let old = {
		let mut stores = GLOBAL_STORES.write().await;
		let store = ensure_global_store(&mut stores, device_id)?;
		let previous = store.value.0[position as usize].take();
		store.save()?;
		previous
	};

	if let Some(prev) = old {
		if !is_position_overridden(device_id, position).await {
			emit_disappear(&prev).await;
		}
	}

	Ok(())
}

pub async fn on_device_connected(device_id: &str) {
	let globals = match get_global_keys(device_id).await {
		Ok(keys) => keys,
		Err(error) => {
			log::warn!("Failed to load global piano keys for {device_id}: {error}");
			return;
		}
	};

	let profile_overrides = {
		let mut locks = crate::store::profiles::acquire_locks_mut().await;
		DEVICES
			.get(device_id)
			.and_then(|device| {
				let selected = locks.device_stores.get_selected_profile(device_id).ok()?;
				let store = locks.profile_stores.get_profile_store(&device, &selected).ok()?;
				Some(store.value.piano_keys.iter().map(|s| s.is_some()).collect::<Vec<_>>())
			})
			.unwrap_or_default()
	};

	for (idx, slot) in globals.into_iter().enumerate() {
		if profile_overrides.get(idx).copied().unwrap_or(false) {
			continue;
		}
		if let Some(instance) = slot {
			emit_appear(&instance).await;
		}
	}
}

pub async fn on_device_disconnected(device_id: &str) {
	let globals = {
		let mut stores = GLOBAL_STORES.write().await;
		stores.remove(device_id).map(|s| s.value.0)
	};
	if let Some(keys) = globals {
		for instance in keys.into_iter().flatten() {
			emit_disappear(&instance).await;
		}
	}
}

pub async fn on_override_added(device_id: &str, position: u8) {
	let global = {
		let mut stores = GLOBAL_STORES.write().await;
		ensure_global_store(&mut stores, device_id)
			.ok()
			.and_then(|s| s.value.0.get(position as usize)?.clone())
	};
	if let Some(instance) = global {
		emit_disappear(&instance).await;
	}
}

pub async fn on_override_removed(device_id: &str, position: u8) {
	if !DEVICES.contains_key(device_id) {
		return;
	}
	let global = {
		let mut stores = GLOBAL_STORES.write().await;
		ensure_global_store(&mut stores, device_id)
			.ok()
			.and_then(|s| s.value.0.get(position as usize)?.clone())
	};
	if let Some(instance) = global {
		emit_appear(&instance).await;
	}
}

pub async fn on_profile_switched(device_id: &str, old_overrides: &[bool], new_overrides: &[bool]) {
	let Ok(globals) = get_global_keys(device_id).await else {
		return;
	};
	for (idx, slot) in globals.into_iter().enumerate() {
		let Some(instance) = slot else { continue };
		let was_overridden = old_overrides.get(idx).copied().unwrap_or(false);
		let now_overridden = new_overrides.get(idx).copied().unwrap_or(false);
		if !was_overridden && now_overridden {
			emit_disappear(&instance).await;
		} else if was_overridden && !now_overridden {
			emit_appear(&instance).await;
		}
	}
}

async fn resolve_active_key(device_id: &str, key_idx: usize) -> Option<(ActionInstance, KeyDownTarget)> {
	let (profile_name, profile_keys) = {
		let mut locks = crate::store::profiles::acquire_locks_mut().await;
		DEVICES
			.get(device_id)
			.and_then(|device| {
				let selected = locks.device_stores.get_selected_profile(device_id).ok()?;
				let store = locks.profile_stores.get_profile_store(&device, &selected).ok()?;
				Some((selected, store.value.piano_keys.clone()))
			})
			.unwrap_or_default()
	};

	let mut stores = GLOBAL_STORES.write().await;
	let global_keys = ensure_global_store(&mut stores, device_id).ok().map(|s| s.value.0.as_slice()).unwrap_or(&[]);
	resolve_key(&profile_keys, global_keys, key_idx).map(|(inst, is_override)| {
		let target = if is_override {
			KeyDownTarget::ProfileOverride(profile_name)
		} else {
			KeyDownTarget::Global
		};
		(inst.clone(), target)
	})
}

async fn mutate_target_instance<F>(device_id: &str, key_idx: usize, target: &KeyDownTarget, f: F)
where
	F: FnOnce(&mut ActionInstance),
{
	match target {
		KeyDownTarget::ProfileOverride(profile_id) => {
			let mut locks = crate::store::profiles::acquire_locks_mut().await;
			let Some(device) = DEVICES.get(device_id) else {
				return;
			};
			if let Ok(store) = locks.profile_stores.get_profile_store_mut(&device, profile_id).await {
				if let Some(Some(instance)) = store.value.piano_keys.get_mut(key_idx) {
					f(instance);
					store.value.stale = true;
				}
			}
		}
		KeyDownTarget::Global => {
			let mut stores = GLOBAL_STORES.write().await;
			if let Ok(store) = ensure_global_store(&mut stores, device_id) {
				if let Some(Some(instance)) = store.value.0.get_mut(key_idx) {
					f(instance);
					let _ = store.save();
				}
			}
		}
	}
}

pub async fn on_piano_key(device_id: &str, key_idx: u8, pressed: bool) {
	if key_idx as usize >= PIANO_KEY_COUNT {
		return;
	}
	if crate::device_sleep::note_activity(device_id).await.unwrap_or(false) {
		return;
	}

	if pressed {
		let Some((instance, target)) = resolve_active_key(device_id, key_idx as usize).await else {
			log::debug!("MiniLab 3 piano key {key_idx} down (unbound)");
			return;
		};

		KEY_DOWN_TARGETS.insert((device_id.to_owned(), key_idx), target.clone());
		driver::update_oled(format!("Key {}", key_idx + 1), action_label(&instance), None, false).await;

		if instance.action.uuid == "opendeck.multiaction" {
			let children = instance.children.clone().unwrap_or_default();
			let delays: Vec<u64> = instance
				.settings
				.get("delays")
				.and_then(|v| v.as_array())
				.map(|arr| arr.iter().filter_map(|v| v.as_u64()).collect())
				.unwrap_or_default();

			for (i, child) in children.iter().enumerate() {
				if let Err(error) = send_to_plugin(&child.action.plugin, &build_key_event("keyDown", child)).await {
					log::warn!("MiniLab 3 piano multiaction keyDown error: {error}");
				}
				tokio::time::sleep(Duration::from_millis(100)).await;
				if let Err(error) = send_to_plugin(&child.action.plugin, &build_key_event("keyUp", child)).await {
					log::warn!("MiniLab 3 piano multiaction keyUp error: {error}");
				}
				let delay = delays.get(i).copied().unwrap_or(100);
				if delay > 0 {
					tokio::time::sleep(Duration::from_millis(delay)).await;
				}
			}

			mutate_target_instance(device_id, key_idx as usize, &target, |inst| {
				if let Some(children) = &mut inst.children {
					for child in children.iter_mut() {
						if child.states.len() == 2 && !child.action.disable_automatic_states {
							child.current_state = (child.current_state + 1) % (child.states.len() as u16);
						}
					}
				}
			})
			.await;
		} else if instance.action.uuid == "opendeck.toggleaction" {
			let Some(children) = instance.children.as_ref().filter(|c| !c.is_empty()) else {
				return;
			};
			let idx = (instance.current_state as usize) % children.len();
			let child = &children[idx];
			if let Err(error) = send_to_plugin(&child.action.plugin, &build_key_event("keyDown", child)).await {
				log::warn!("MiniLab 3 piano toggleaction keyDown error: {error}");
			}
		} else if let Err(error) = send_to_plugin(&instance.action.plugin, &build_key_event("keyDown", &instance)).await {
			log::warn!("MiniLab 3 piano keyDown error: {error}");
		}
	} else {
		let Some((_, target)) = KEY_DOWN_TARGETS.remove(&(device_id.to_owned(), key_idx)) else {
			return;
		};

		let current = match &target {
			KeyDownTarget::ProfileOverride(profile_id) => {
				let locks = crate::store::profiles::acquire_locks().await;
				DEVICES.get(device_id).and_then(|device| {
					let store = locks.profile_stores.get_profile_store(&device, profile_id).ok()?;
					store.value.piano_keys.get(key_idx as usize)?.clone()
				})
			}
			KeyDownTarget::Global => {
				let mut stores = GLOBAL_STORES.write().await;
				ensure_global_store(&mut stores, device_id)
					.ok()
					.and_then(|s| s.value.0.get(key_idx as usize)?.clone())
			}
		};

		let Some(mut instance) = current else {
			return;
		};

		if instance.action.uuid == "opendeck.toggleaction" {
			let Some(children) = instance.children.as_ref().filter(|c| !c.is_empty()) else {
				return;
			};
			let idx = (instance.current_state as usize) % children.len();
			let child = &children[idx];
			if let Err(error) = send_to_plugin(&child.action.plugin, &build_key_event("keyUp", child)).await {
				log::warn!("MiniLab 3 piano toggleaction keyUp error: {error}");
			}
			let next_state = ((idx + 1) % children.len()) as u16;
			mutate_target_instance(device_id, key_idx as usize, &target, |inst| {
				inst.current_state = next_state;
			})
			.await;
		} else if instance.action.uuid != "opendeck.multiaction" {
			if instance.states.len() == 2 && !instance.action.disable_automatic_states {
				instance.current_state = (instance.current_state + 1) % (instance.states.len() as u16);
				let next_state = instance.current_state;
				mutate_target_instance(device_id, key_idx as usize, &target, |inst| {
					inst.current_state = next_state;
				})
				.await;
			}
			if let Err(error) = send_to_plugin(&instance.action.plugin, &build_key_event("keyUp", &instance)).await {
				log::warn!("MiniLab 3 piano keyUp error: {error}");
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::shared::ActionState;

	fn dummy_instance(name: &str, profile: &str, position: u8) -> ActionInstance {
		ActionInstance {
			action: Action {
				name: name.to_owned(),
				uuid: format!("test.{name}"),
				plugin: "test.plugin".to_owned(),
				tooltip: String::new(),
				icon: String::new(),
				disable_automatic_states: false,
				visible_in_action_list: true,
				supported_in_multi_actions: true,
				property_inspector: String::new(),
				controllers: vec!["Keypad".to_owned()],
				encoder: None,
				states: vec![ActionState::default()],
			},
			context: ActionContext {
				device: "ml3-minilab3".to_owned(),
				profile: profile.to_owned(),
				controller: "Keypad".to_owned(),
				position,
				index: 0,
			},
			states: vec![ActionState::default()],
			current_state: 0,
			settings: serde_json::json!({}),
			children: None,
			pad_force: None,
		}
	}

	#[test]
	fn profile_override_beats_global_and_none_falls_back() {
		let mut global = vec![None; PIANO_KEY_COUNT];
		let mut profile = vec![None; PIANO_KEY_COUNT];

		global[0] = Some(dummy_instance("GlobalC3", GLOBAL_PIANO_PROFILE, 0));
		global[5] = Some(dummy_instance("GlobalF3", GLOBAL_PIANO_PROFILE, 5));
		profile[0] = Some(dummy_instance("OverrideC3", "Editing", 0));

		let (inst0, is_override0) = resolve_key(&profile, &global, 0).unwrap();
		assert_eq!(inst0.action.name, "OverrideC3");
		assert!(is_override0);

		let (inst5, is_override5) = resolve_key(&profile, &global, 5).unwrap();
		assert_eq!(inst5.action.name, "GlobalF3");
		assert!(!is_override5);

		assert!(resolve_key(&profile, &global, 12).is_none());
	}
}

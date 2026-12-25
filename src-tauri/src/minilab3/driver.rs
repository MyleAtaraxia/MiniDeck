use super::protocol::{
	DEVICE_ID, DEVICE_NAME, MiniLabEvent, PadBank, ProtocolState, encode_enter_daw_mode, encode_exit_daw_mode, encode_oled, encode_pad_rgb, extract_dominant_rgb, parse_hex_colour,
	rgb8_to_rgb7,
};
use crate::events::inbound;
use crate::shared::DEVICES;

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

use midir::{Ignore, MidiInput, MidiInputConnection, MidiInputPort, MidiOutput, MidiOutputConnection, MidiOutputPort};
use serde::Serialize;
use tauri::Emitter;
use tokio::sync::{Mutex, mpsc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state")]
pub enum MiniLab3Status {
	Connected,
	Disconnected,
	Busy { reason: String },
	Paused,
}

#[derive(Clone, Serialize)]
pub struct OledUpdateEvent {
	pub line1: String,
	pub line2: String,
	pub progress: Option<u8>,
}

#[derive(Clone, Serialize)]
pub struct BankChangedEvent {
	pub bank: String,
}

#[derive(Clone, Serialize)]
pub struct ProfileSwitchedEvent {
	pub device: String,
	pub profile: String,
}

struct ActiveConnection {
	out: MidiOutputConnection,
	_daw_in: MidiInputConnection<()>,
	_main_in: Option<MidiInputConnection<()>>,
	daw_out_name: String,
	daw_in_name: String,
	event_task: tokio::task::JoinHandle<()>,
}

struct DriverState {
	status: MiniLab3Status,
	paused: bool,
	conn: Option<ActiveConnection>,
	bank: PadBank,
	shift_held: bool,
	brightness: u8,
	pad_colors: [(u8, u8, u8); 16],
	last_oled: (String, String, Option<u8>),
	last_activity: std::time::Instant,
}

impl Default for DriverState {
	fn default() -> Self {
		Self {
			status: MiniLab3Status::Disconnected,
			paused: false,
			conn: None,
			bank: PadBank::A,
			shift_held: false,
			brightness: 100,
			pad_colors: [(0, 0, 0); 16],
			last_oled: ("MiniDeck".to_owned(), "Default".to_owned(), None),
			last_activity: std::time::Instant::now(),
		}
	}
}

static STATE: LazyLock<Mutex<DriverState>> = LazyLock::new(|| Mutex::new(DriverState::default()));
static PAD_VELOCITY_THRESHOLD: AtomicU8 = AtomicU8::new(1);
static PAD_VELOCITY_OVERRIDES: [AtomicU8; 16] = [const { AtomicU8::new(0) }; 16];

pub fn set_pad_velocity_threshold(threshold: u8) {
	PAD_VELOCITY_THRESHOLD.store(threshold.clamp(1, 127), Ordering::Relaxed);
}

pub fn set_pad_velocity_override(position: u8, threshold: Option<u8>) {
	if let Some(slot) = PAD_VELOCITY_OVERRIDES.get(position as usize) {
		slot.store(threshold.map(|v| v.clamp(1, 127)).unwrap_or(0), Ordering::Relaxed);
	}
}

pub async fn sync_pad_velocity_overrides() {
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let Some(device) = DEVICES.get(DEVICE_ID) else {
		return;
	};
	let Ok(selected) = locks.device_stores.get_selected_profile(DEVICE_ID) else {
		return;
	};
	let Ok(store) = locks.profile_stores.get_profile_store(&device, &selected) else {
		return;
	};
	for (i, atomic) in PAD_VELOCITY_OVERRIDES.iter().enumerate() {
		let val = store.value.keys.get(i).and_then(|slot| slot.as_ref()).and_then(|inst| inst.pad_force).map(|v| v.clamp(1, 127)).unwrap_or(0);
		atomic.store(val, Ordering::Relaxed);
	}
}

fn emit_event<T: Serialize + Clone>(event: &str, payload: T) {
	if let Some(app) = crate::APP_HANDLE.get() {
		let _ = app.emit(event, payload);
	}
}

fn set_status(state: &mut DriverState, next: MiniLab3Status) {
	if state.status != next {
		state.status = next.clone();
		emit_event("minilab3_status", next);
	}
}

fn is_main_port_name(name: &str) -> bool {
	let lower = name.to_lowercase();
	lower.contains("minilab3")
		&& !lower.contains("midiout2")
		&& !lower.contains("midiout3")
		&& !lower.contains("midiout4")
		&& !lower.contains("midiin2")
		&& !lower.contains("midiin3")
		&& !lower.contains("midiin4")
		&& !lower.contains("din")
		&& !lower.contains("alv")
		&& !lower.contains("mcu")
}

fn is_daw_out_name(name: &str) -> bool {
	let lower = name.to_lowercase();
	lower.contains("minilab3") && (lower.contains("midiout2") || lower.contains("daw"))
}

fn is_daw_in_name(name: &str) -> bool {
	let lower = name.to_lowercase();
	lower.contains("minilab3") && (lower.contains("midiin2") || lower.contains("daw"))
}

fn find_primary_out_port(midi_out: &MidiOutput) -> Option<(MidiOutputPort, String)> {
	// Prefer main "Minilab3 MIDI" port (carries DAW SysEx, OLED, and Pad RGB LEDs on Windows);
	// fall back to DAW/MIDIOUT2 if a platform names the DAW port separately.
	midi_out
		.ports()
		.into_iter()
		.find_map(|port| {
			let name = midi_out.port_name(&port).ok()?;
			is_main_port_name(&name).then_some((port, name))
		})
		.or_else(|| {
			midi_out.ports().into_iter().find_map(|port| {
				let name = midi_out.port_name(&port).ok()?;
				is_daw_out_name(&name).then_some((port, name))
			})
		})
}

fn find_primary_in_port(midi_in: &MidiInput) -> Option<(MidiInputPort, String)> {
	midi_in
		.ports()
		.into_iter()
		.find_map(|port| {
			let name = midi_in.port_name(&port).ok()?;
			is_main_port_name(&name).then_some((port, name))
		})
		.or_else(|| {
			midi_in.ports().into_iter().find_map(|port| {
				let name = midi_in.port_name(&port).ok()?;
				is_daw_in_name(&name).then_some((port, name))
			})
		})
}

fn find_secondary_in_port(midi_in: &MidiInput, primary_name: &str) -> Option<(MidiInputPort, String)> {
	midi_in.ports().into_iter().find_map(|port| {
		let name = midi_in.port_name(&port).ok()?;
		(name != primary_name && is_daw_in_name(&name)).then_some((port, name))
	})
}

fn send_pad_led_raw(out: &mut MidiOutputConnection, bank: PadBank, pad_idx: u8, rgb8: (u8, u8, u8), brightness: u8) -> bool {
	let (r, g, b) = rgb8_to_rgb7(rgb8.0, rgb8.1, rgb8.2, brightness);
	if let Some(msg) = encode_pad_rgb(bank, pad_idx, r, g, b) {
		out.send(&msg).is_ok()
	} else {
		true
	}
}

fn sync_active_bank_leds(state: &mut DriverState) -> bool {
	let bank = state.bank;
	let offset = bank.offset() as usize;
	let brightness = state.brightness;
	let colors = state.pad_colors;
	let Some(conn) = state.conn.as_mut() else {
		return false;
	};
	for i in 0..8u8 {
		if !send_pad_led_raw(&mut conn.out, bank, i, colors[offset + i as usize], brightness) {
			return false;
		}
	}
	true
}

fn sync_shift_encoder_leds(state: &mut DriverState, bound: [bool; 8]) {
	let bank = state.bank;
	let brightness = state.brightness;
	let Some(conn) = state.conn.as_mut() else {
		return;
	};
	for (i, &is_bound) in bound.iter().enumerate() {
		let rgb = if is_bound { (0, 200, 255) } else { (24, 24, 24) };
		let _ = send_pad_led_raw(&mut conn.out, bank, i as u8, rgb, brightness);
	}
}

fn clear_hardware_leds(out: &mut MidiOutputConnection) {
	for bank in [PadBank::A, PadBank::B] {
		for i in 0..8u8 {
			if let Some(msg) = encode_pad_rgb(bank, i, 0, 0, 0) {
				let _ = out.send(&msg);
			}
		}
	}
}

fn teardown_connection(conn: ActiveConnection, send_exit: bool) {
	let mut out = conn.out;
	conn.event_task.abort();
	if send_exit {
		clear_hardware_leds(&mut out);
		let _ = out.send(&encode_exit_daw_mode());
	}
	drop(out);
	drop(conn._daw_in);
	drop(conn._main_in);
}

fn send_oled_internal(state: &mut DriverState, line1: String, line2: String, progress: Option<u8>, persistent: bool) -> bool {
	state.last_oled = (line1.clone(), line2.clone(), progress);
	emit_event(
		"minilab3_oled_update",
		OledUpdateEvent {
			line1: line1.clone(),
			line2: line2.clone(),
			progress,
		},
	);
	let Some(conn) = state.conn.as_mut() else {
		return false;
	};
	conn.out.send(&encode_oled(&line1, &line2, progress, persistent)).is_ok()
}

/// Update the MiniLab 3 OLED screen and emit `"minilab3_oled_update"`.
pub async fn update_oled(line1: impl Into<String>, line2: impl Into<String>, progress: Option<u8>, persistent: bool) {
	let mut state = STATE.lock().await;
	state.last_activity = std::time::Instant::now();
	send_oled_internal(&mut state, line1.into(), line2.into(), progress, persistent);
}

pub(super) async fn idle_snapshot() -> Option<(PadBank, std::time::Duration)> {
	let state = STATE.lock().await;
	if state.conn.is_some() && !state.paused && state.status == MiniLab3Status::Connected {
		Some((state.bank, state.last_activity.elapsed()))
	} else {
		None
	}
}

pub(super) async fn update_idle_oled(line1: String, line2: String, progress: Option<u8>) {
	let mut state = STATE.lock().await;
	if state.conn.is_none() || state.paused || state.status != MiniLab3Status::Connected {
		return;
	}
	if state.last_oled.0 == line1 && state.last_oled.1 == line2 && state.last_oled.2 == progress {
		return;
	}
	send_oled_internal(&mut state, line1, line2, progress, true);
}

/// Handle fader changes (0..4, value 0..=127) via WASAPI / soft takeover / dial adapter.
pub async fn on_fader_change(device_id: &str, fader_idx: u8, value: u8) {
	super::faders::on_fader_change(device_id, fader_idx, value).await;
}

/// Handle 25 mini-key presses/releases (0..25) via per-profile override or global binding.
pub async fn on_piano_key(device_id: &str, key_idx: u8, pressed: bool) {
	super::piano::on_piano_key(device_id, key_idx, pressed).await;
}

async fn get_bound_encoders() -> [bool; 8] {
	let mut bound = [false; 8];
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let Some(device) = DEVICES.get(DEVICE_ID) else {
		return bound;
	};
	let selected = match locks.device_stores.get_selected_profile(DEVICE_ID) {
		Ok(p) => p,
		Err(_) => return bound,
	};
	if let Ok(store) = locks.profile_stores.get_profile_store(&device, &selected) {
		for (i, slot) in store.value.sliders.iter().take(8).enumerate() {
			bound[i] = slot.is_some();
		}
	}
	bound
}

pub(super) async fn get_slot_label(controller: &str, position: u8) -> Option<String> {
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let device = DEVICES.get(DEVICE_ID)?;
	let selected = locks.device_stores.get_selected_profile(DEVICE_ID).ok()?;
	let store = locks.profile_stores.get_profile_store(&device, &selected).ok()?;
	let slot = match controller {
		"Encoder" => store.value.sliders.get(position as usize)?,
		_ => store.value.keys.get(position as usize)?,
	};
	let instance = slot.as_ref()?;
	let state = instance.states.get(instance.current_state as usize);
	let label = state
		.and_then(|s| s.text_override.as_deref())
		.filter(|s| !s.trim().is_empty())
		.or_else(|| state.map(|s| s.text.as_str()).filter(|s| !s.trim().is_empty()))
		.or_else(|| (!instance.action.name.trim().is_empty()).then_some(instance.action.name.as_str()))
		.unwrap_or("Action");
	let first_line = label
		.lines()
		.map(str::trim)
		.find(|line| !line.is_empty())
		.unwrap_or("Action");
	Some(first_line.to_owned())
}

async fn switch_minilab3_profile(profile_id: &str) {
	if let Err(error) = crate::events::frontend::profiles::set_selected_profile(DEVICE_ID.to_owned(), profile_id.to_owned()).await {
		log::warn!("MiniLab 3 failed to switch profile to {profile_id}: {error}");
		return;
	}

	let event = ProfileSwitchedEvent {
		device: DEVICE_ID.to_owned(),
		profile: profile_id.to_owned(),
	};
	emit_event("switch_profile", event.clone());
	emit_event("minilab3_profile_switched", event);
	update_oled("Profile", profile_id, None, true).await;
}

async fn cycle_profile(ticks: i16) {
	let Ok(mut profiles) = crate::store::profiles::get_device_profiles(DEVICE_ID) else {
		return;
	};
	if profiles.is_empty() {
		return;
	}
	profiles.sort();
	let current = crate::store::profiles::DEVICE_STORES
		.write()
		.await
		.get_selected_profile(DEVICE_ID)
		.unwrap_or_else(|_| profiles[0].clone());
	let idx = profiles.iter().position(|p| p == &current).unwrap_or(0);
	let next_idx = if ticks > 0 {
		(idx + 1) % profiles.len()
	} else {
		(idx + profiles.len() - 1) % profiles.len()
	};
	let next_profile = profiles[next_idx].clone();
	if next_profile != current {
		switch_minilab3_profile(&next_profile).await;
	} else {
		update_oled("Profile", &current, None, true).await;
	}
}

async fn handle_midi_event(event: MiniLabEvent) {
	let press = |position| inbound::PayloadEvent {
		payload: inbound::devices::PressPayload {
			device: DEVICE_ID.to_owned(),
			position,
		},
	};

	match event {
		MiniLabEvent::Pad { position, pressed } => {
			if pressed {
				if let Some(label) = get_slot_label("Keypad", position).await {
					update_oled(format!("Pad {}", (position % 8) + 1), label, None, false).await;
				}
			}
			let res = if pressed {
				inbound::devices::key_down(press(position)).await
			} else {
				inbound::devices::key_up(press(position)).await
			};
			if let Err(error) = res {
				log::warn!("MiniLab 3 pad event error: {error}");
			}
		}
		MiniLabEvent::EncoderRotate { index, ticks, value } => {
			let pct = ((value as u32 * 100) / 127) as u8;
			if let Some(label) = get_slot_label("Encoder", index).await {
				update_oled(label, format!("{pct}%"), Some(value), false).await;
			}
			let abs_level = (pct as f32) / 100.0;
			if let Err(error) = crate::events::outbound::encoder::dial_rotate_absolute(DEVICE_ID, index, ticks, Some(abs_level)).await {
				log::warn!("MiniLab 3 encoder rotate error: {error}");
			}
		}
		MiniLabEvent::EncoderPress { index, pressed } => {
			let res = if pressed {
				inbound::devices::encoder_down(press(index)).await
			} else {
				inbound::devices::encoder_up(press(index)).await
			};
			if let Err(error) = res {
				log::warn!("MiniLab 3 encoder press error: {error}");
			}
		}
		MiniLabEvent::Fader { index, value } => {
			on_fader_change(DEVICE_ID, index, value).await;
		}
		MiniLabEvent::PianoKey { key, pressed } => {
			on_piano_key(DEVICE_ID, key, pressed).await;
		}
		MiniLabEvent::Shift { held } => {
			if held {
				let bound = get_bound_encoders().await;
				let mut state = STATE.lock().await;
				state.shift_held = true;
				sync_shift_encoder_leds(&mut state, bound);
			} else {
				let mut state = STATE.lock().await;
				state.shift_held = false;
				let _ = sync_active_bank_leds(&mut state);
			}
		}
		MiniLabEvent::BankChanged { bank } => {
			let mut state = STATE.lock().await;
			if state.bank != bank {
				state.bank = bank;
				emit_event("minilab3_bank_changed", BankChangedEvent { bank: bank.as_str().to_owned() });
				if !state.shift_held {
					let _ = sync_active_bank_leds(&mut state);
				}
			}
		}
		MiniLabEvent::MainEncoderRotate { ticks } => {
			cycle_profile(ticks).await;
		}
		MiniLabEvent::MainEncoderClick { pressed } => {
			if !pressed {
				return;
			}
			let active_bank = {
				let mut state = STATE.lock().await;
				if !state.shift_held {
					let _ = sync_active_bank_leds(&mut state);
				}
				state.bank
			};
			let current = crate::store::profiles::DEVICE_STORES
				.write()
				.await
				.get_selected_profile(DEVICE_ID)
				.unwrap_or_else(|_| "Default".to_owned());
			update_oled(current, format!("Bank {}", active_bank.as_str()), None, true).await;
		}
	}
}

fn open_connections() -> Result<ActiveConnection, MiniLab3Status> {
	let midi_out = MidiOutput::new("minideck-ml3-out").map_err(|e| MiniLab3Status::Busy { reason: e.to_string() })?;
	let all_out: Vec<String> = midi_out.ports().iter().filter_map(|p| midi_out.port_name(p).ok()).collect();
	let (daw_out_port, daw_out_name) = find_primary_out_port(&midi_out).ok_or(MiniLab3Status::Disconnected)?;

	let mut daw_midi_in = MidiInput::new("minideck-ml3-daw-in").map_err(|e| MiniLab3Status::Busy { reason: e.to_string() })?;
	daw_midi_in.ignore(Ignore::None);
	let all_in: Vec<String> = daw_midi_in.ports().iter().filter_map(|p| daw_midi_in.port_name(p).ok()).collect();
	let (daw_in_port, daw_in_name) = find_primary_in_port(&daw_midi_in).ok_or(MiniLab3Status::Disconnected)?;

	log::info!("MiniLab 3 MIDI ports found — out: {:?}, in: {:?}", all_out, all_in);

	let mut out = midi_out.connect(&daw_out_port, "minideck-daw-out").map_err(|e| MiniLab3Status::Busy {
		reason: format!("Failed to open {daw_out_name}: {e}"),
	})?;

	let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
	let tx_daw = tx.clone();
	let daw_in = daw_midi_in
		.connect(
			&daw_in_port,
			"minideck-daw-in",
			move |_ts, msg, _| {
				let _ = tx_daw.send(msg.to_vec());
			},
			(),
		)
		.map_err(|e| MiniLab3Status::Busy {
			reason: format!("Failed to open {daw_in_name}: {e}"),
		})?;

	let primary_in_name = daw_in_name.clone();
	let main_in = MidiInput::new("minideck-ml3-secondary-in").ok().and_then(|mut mi| {
		mi.ignore(Ignore::None);
		let (port, name) = find_secondary_in_port(&mi, &primary_in_name)?;
		let tx_main = tx.clone();
		match mi.connect(
			&port,
			"minideck-secondary-in",
			move |_ts, msg, _| {
				let _ = tx_main.send(msg.to_vec());
			},
			(),
		) {
			Ok(conn) => Some(conn),
			Err(error) => {
				log::warn!("MiniLab 3 secondary MIDI port {name} unavailable: {error}");
				None
			}
		}
	});

	if let Err(error) = out.send(&encode_enter_daw_mode()) {
		return Err(MiniLab3Status::Busy {
			reason: format!("Failed to send DAW handshake: {error}"),
		});
	}

	PAD_VELOCITY_THRESHOLD.store(crate::store::get_settings().value.pad_velocity_threshold.clamp(1, 127), Ordering::Relaxed);

	let event_task = tokio::spawn(async move {
		let mut protocol = ProtocolState::new();
		while let Some(raw) = rx.recv().await {
			protocol.pad_velocity_threshold = PAD_VELOCITY_THRESHOLD.load(Ordering::Relaxed);
			for (i, atomic) in PAD_VELOCITY_OVERRIDES.iter().enumerate() {
				protocol.pad_velocity_overrides[i] = atomic.load(Ordering::Relaxed);
			}
			let decoded = protocol.decode_message(&raw);
			if decoded.is_empty() && raw.len() >= 3 && (raw[0] & 0xF0) == 0xB0 {
				log::debug!("MiniLab 3 unhandled CC: status=0x{:02X} cc={} val={}", raw[0], raw[1], raw[2]);
			}
			for ev in decoded {
				handle_midi_event(ev).await;
			}
		}
	});

	log::info!("Opened MiniLab 3 DAW ports (out: {daw_out_name}, in: {daw_in_name})");

	Ok(ActiveConnection {
		out,
		_daw_in: daw_in,
		_main_in: main_in,
		daw_out_name,
		daw_in_name,
		event_task,
	})
}

fn ports_present(daw_out_name: &str, daw_in_name: &str) -> bool {
	let out_ok = MidiOutput::new("minideck-ml3-probe-out")
		.ok()
		.is_some_and(|m| m.ports().iter().any(|p| m.port_name(p).ok().as_deref() == Some(daw_out_name)));
	let in_ok = MidiInput::new("minideck-ml3-probe-in")
		.ok()
		.is_some_and(|m| m.ports().iter().any(|p| m.port_name(p).ok().as_deref() == Some(daw_in_name)));
	out_ok && in_ok
}

/// Poll for MiniLab 3 hot-plug connect / disconnect. Called periodically from background loop.
pub async fn poll_device() {
	let action = {
		let mut state = STATE.lock().await;
		if state.paused {
			return;
		}
		if let Some(conn) = state.conn.as_ref() {
			if ports_present(&conn.daw_out_name, &conn.daw_in_name) {
				return;
			}
			let old = state.conn.take().unwrap();
			teardown_connection(old, false);
			set_status(&mut state, MiniLab3Status::Disconnected);
			Some(false)
		} else {
			match open_connections() {
				Ok(conn) => {
					state.conn = Some(conn);
					state.shift_held = false;
					set_status(&mut state, MiniLab3Status::Connected);
					let _ = sync_active_bank_leds(&mut state);
					let (l1, l2, prog) = state.last_oled.clone();
					let _ = send_oled_internal(&mut state, l1, l2, prog, true);
					Some(true)
				}
				Err(status) => {
					set_status(&mut state, status);
					None
				}
			}
		}
	};

	match action {
		Some(true) => {
			log::info!("Connected to {DEVICE_NAME}");
			if !DEVICES.contains_key(DEVICE_ID) {
				let res = inbound::devices::register_device(
					"",
					inbound::PayloadEvent {
						payload: crate::shared::DeviceInfo {
							id: DEVICE_ID.to_owned(),
							plugin: String::new(),
							name: DEVICE_NAME.to_owned(),
							rows: 2,
							columns: 8,
							encoders: 12,
							touchpoints: 0,
							infobars: 0,
							faders: 4,
							piano_keys: 25,
							r#type: 7,
						},
					},
				)
				.await;
				if let Err(error) = res {
					log::error!("Failed to register MiniLab 3: {error}");
				}
			}
			super::faders::on_profile_switched().await;
			super::piano::on_device_connected(DEVICE_ID).await;
			sync_pad_velocity_overrides().await;
			// Allow MiniLab 3 firmware to finish switching into DAW mode before writing OLED + LEDs.
			tokio::time::sleep(std::time::Duration::from_millis(150)).await;
			{
				let mut state = STATE.lock().await;
				let _ = sync_active_bank_leds(&mut state);
			}
			let active_profile = crate::store::profiles::DEVICE_STORES
				.write()
				.await
				.get_selected_profile(DEVICE_ID)
				.unwrap_or_else(|_| "Default".to_owned());
			update_oled("MiniDeck", active_profile, None, true).await;
		}
		Some(false) => {
			log::info!("Disconnected from {DEVICE_NAME}");
			super::piano::on_device_disconnected(DEVICE_ID).await;
			let _ = inbound::devices::deregister_device(
				"",
				inbound::PayloadEvent {
					payload: DEVICE_ID.to_owned(),
				},
			)
			.await;
		}
		None => {}
	}
}

pub async fn get_status() -> MiniLab3Status {
	STATE.lock().await.status.clone()
}

pub async fn is_paused() -> bool {
	STATE.lock().await.paused
}

/// Pause or resume MIDI ownership so a DAW can open the MiniLab 3 ports cleanly.
pub async fn set_paused(paused: bool) -> MiniLab3Status {
	if paused {
		let mut state = STATE.lock().await;
		state.paused = true;
		if let Some(conn) = state.conn.take() {
			teardown_connection(conn, true);
		}
		set_status(&mut state, MiniLab3Status::Paused);
		return state.status.clone();
	}

	{
		let mut state = STATE.lock().await;
		state.paused = false;
		if state.status == MiniLab3Status::Paused {
			set_status(&mut state, MiniLab3Status::Disconnected);
		}
	}
	poll_device().await;
	get_status().await
}

/// Re-enter DAW mode and restore RGB LEDs + OLED after Windows sleep/wake.
pub async fn resync_after_wake() {
	let needs_reconnect = {
		let mut state = STATE.lock().await;
		if state.paused {
			return;
		}
		if let Some(conn) = state.conn.as_mut() {
			let ok = conn.out.send(&encode_enter_daw_mode()).is_ok();
			if ok {
				let _ = sync_active_bank_leds(&mut state);
				let (l1, l2, prog) = state.last_oled.clone();
				let _ = send_oled_internal(&mut state, l1, l2, prog, true);
				false
			} else {
				let old = state.conn.take().unwrap();
				teardown_connection(old, false);
				set_status(&mut state, MiniLab3Status::Disconnected);
				true
			}
		} else {
			true
		}
	};

	if needs_reconnect {
		poll_device().await;
	}
}

async fn resolve_led_override(context: &crate::shared::Context) -> Option<(u8, u8, u8)> {
	let locks = crate::store::profiles::acquire_locks().await;
	let slot = crate::store::profiles::get_slot(context, &locks).await.ok()?;
	let instance = slot.as_ref()?;
	let state = instance.states.get(instance.current_state as usize)?;
	let hex = state.led_colour.as_deref()?;
	parse_hex_colour(hex)
}

pub async fn update_image(context: &crate::shared::Context, image: Option<&str>) -> Result<(), anyhow::Error> {
	if context.controller != "Keypad" || context.position >= 16 {
		return Ok(());
	}

	// Clearing a pad (image == None) is called from will_disappear while PROFILE_STORES/DEVICE_STORES
	// write locks are held (e.g. remove_instance / move_instance), so never acquire profile locks here.
	let rgb = match image {
		None => (0, 0, 0),
		Some(uri) => {
			if let Some(override_rgb) = resolve_led_override(context).await {
				override_rgb
			} else {
				extract_dominant_rgb(uri).unwrap_or((0, 0, 0))
			}
		}
	};

	let mut state = STATE.lock().await;
	state.pad_colors[context.position as usize] = rgb;
	let bank = state.bank;
	let offset = bank.offset();
	let brightness = state.brightness;
	if !state.shift_held && context.position >= offset && context.position < offset + 8 {
		if let Some(conn) = state.conn.as_mut() {
			let _ = send_pad_led_raw(&mut conn.out, bank, context.position - offset, rgb, brightness);
		}
	}
	Ok(())
}

pub async fn clear_screen(_device: &str) -> Result<(), anyhow::Error> {
	let mut state = STATE.lock().await;
	state.pad_colors = [(0, 0, 0); 16];
	if let Some(conn) = state.conn.as_mut() {
		clear_hardware_leds(&mut conn.out);
	}
	Ok(())
}

pub async fn set_brightness(_device: &str, brightness: u8) {
	let mut state = STATE.lock().await;
	state.brightness = brightness.min(100);
	if !state.shift_held {
		let _ = sync_active_bank_leds(&mut state);
	}
}

/// Clean DAW-mode exit and LED clear on app exit.
pub async fn shutdown() {
	let mut state = STATE.lock().await;
	state.paused = true;
	if let Some(conn) = state.conn.take() {
		teardown_connection(conn, true);
	}
	state.status = MiniLab3Status::Disconnected;
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn clear_pad_image_does_not_deadlock_while_profile_write_lock_held() {
		let ctx = crate::shared::Context {
			device: DEVICE_ID.to_owned(),
			profile: "Default".to_owned(),
			controller: "Keypad".to_owned(),
			position: 0,
		};

		{
			let mut state = STATE.lock().await;
			state.pad_colors[0] = (120, 40, 200);
		}

		// Simulate remove_instance / move_instance holding acquire_locks_mut() while calling will_disappear(..., true).
		let _locks = crate::store::profiles::acquire_locks_mut().await;
		let result = tokio::time::timeout(std::time::Duration::from_secs(2), update_image(&ctx, None)).await;
		assert!(result.is_ok(), "update_image(None) deadlocked while profile write lock was held");
		assert!(result.unwrap().is_ok());

		let state = STATE.lock().await;
		assert_eq!(state.pad_colors[0], (0, 0, 0));
	}
}

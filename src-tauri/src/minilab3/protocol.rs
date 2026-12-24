use base64::Engine as _;
use image::GenericImageView as _;
use serde::Serialize;

pub const DEVICE_ID: &str = "ml3-minilab3";
pub const DEVICE_NAME: &str = "Arturia MiniLab 3";

pub const SYSEX_HEADER: [u8; 6] = [0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42];
pub const SYSEX_END: u8 = 0xF7;

/// DAW-mode physical pad LED addresses (Pads 1..=8: 0x04..=0x0B).
pub const PAD_LED_IDS: [u8; 8] = [0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B];

/// DAW-mode CC numbers for the 8 endless encoders (absolute 0..=127 in MiniLab 3 DAW mode).
pub const ENCODER_CCS: [u8; 8] = [86, 87, 89, 90, 110, 111, 116, 117];

/// DAW-mode CC numbers for the 4 faders (absolute 0..=127).
pub const FADER_CCS: [u8; 4] = [14, 15, 30, 31];

/// Arturia/User-mode CC numbers for the 4 faders (absolute 0..=127).
pub const ARTURIA_FADER_CCS: [u8; 4] = [82, 83, 85, 17];

pub const MAIN_ENCODER_TURN_CC: u8 = 28;
pub const MAIN_ENCODER_CLICK_CC: u8 = 118;
pub const SHIFT_CC: u8 = 27;

/// MiniLab 3 pad MIDI note ranges on channel 10 (0x99 / 0x89).
pub const PAD_BANK_A_NOTE_START: u8 = 36;
pub const PAD_BANK_B_NOTE_START: u8 = 44;

/// MiniLab 3 default 25 mini-key note range (C3..=C5, notes 48..=72) on channel 1.
pub const PIANO_KEY_NOTE_START: u8 = 48;
pub const PIANO_KEY_COUNT: u8 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum PadBank {
	A,
	B,
}

impl PadBank {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::A => "A",
			Self::B => "B",
		}
	}

	pub fn offset(self) -> u8 {
		match self {
			Self::A => 0,
			Self::B => 8,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MiniLabEvent {
	Pad { position: u8, pressed: bool },
	EncoderRotate { index: u8, ticks: i16, value: u8 },
	EncoderPress { index: u8, pressed: bool },
	Fader { index: u8, value: u8 },
	MainEncoderRotate { ticks: i16 },
	MainEncoderClick { pressed: bool },
	Shift { held: bool },
	BankChanged { bank: PadBank },
	PianoKey { key: u8, pressed: bool },
}

/// Stateful MIDI decoder tracking active pad bank, Shift modifier, and pad velocity thresholds.
#[derive(Clone, Debug)]
pub struct ProtocolState {
	pub bank: PadBank,
	pub shift_held: bool,
	pub pad_velocity_threshold: u8,
	/// Per-pad velocity threshold overrides (0 = use global `pad_velocity_threshold`, 1..=127 = override).
	pub pad_velocity_overrides: [u8; 16],
	active_pads: [bool; 16],
	held_pads: [bool; 16],
	last_held_pad: Option<(u8, u8)>,
	active_shift_encoders: [bool; 8],
	last_encoder_values: [Option<u8>; 8],
}

impl Default for ProtocolState {
	fn default() -> Self {
		Self {
			bank: PadBank::A,
			shift_held: false,
			pad_velocity_threshold: 1,
			pad_velocity_overrides: [0; 16],
			active_pads: [false; 16],
			held_pads: [false; 16],
			last_held_pad: None,
			active_shift_encoders: [false; 8],
			last_encoder_values: [None; 8],
		}
	}
}

fn pad_note_info(note: u8) -> Option<(PadBank, u8, u8)> {
	if (PAD_BANK_A_NOTE_START..PAD_BANK_A_NOTE_START + 8).contains(&note) {
		let pad_idx = note - PAD_BANK_A_NOTE_START;
		Some((PadBank::A, pad_idx, pad_idx))
	} else if (PAD_BANK_B_NOTE_START..PAD_BANK_B_NOTE_START + 8).contains(&note) {
		let pad_idx = note - PAD_BANK_B_NOTE_START;
		Some((PadBank::B, pad_idx, 8 + pad_idx))
	} else {
		None
	}
}

impl ProtocolState {
	pub fn new() -> Self {
		Self::default()
	}

	fn threshold_for_pad(&self, pos: u8) -> u8 {
		let override_thr = self.pad_velocity_overrides[pos as usize];
		if override_thr > 0 { override_thr } else { self.pad_velocity_threshold }.clamp(1, 127)
	}

	fn maybe_trigger_pad(&mut self, pad_idx: u8, pos: u8, force: u8, events: &mut Vec<MiniLabEvent>) {
		if self.active_pads[pos as usize] || self.active_shift_encoders[pad_idx as usize] {
			return;
		}
		if force < self.threshold_for_pad(pos) {
			return;
		}
		if self.shift_held {
			self.active_shift_encoders[pad_idx as usize] = true;
			events.push(MiniLabEvent::EncoderPress { index: pad_idx, pressed: true });
		} else {
			self.active_pads[pos as usize] = true;
			events.push(MiniLabEvent::Pad { position: pos, pressed: true });
		}
	}

	/// Decode a raw MIDI message into one or more logical MiniLab 3 events.
	pub fn decode_message(&mut self, msg: &[u8]) -> Vec<MiniLabEvent> {
		let mut events = Vec::new();
		if msg.len() < 2 {
			return events;
		}

		let status = msg[0];
		let data1 = msg[1];

		// Channel 10 Channel Pressure (2-byte message: [0xD9, pressure]) -> continuous pad force
		if status == 0xD9 {
			if let Some((pad_idx, pos)) = self.last_held_pad {
				if self.held_pads[pos as usize] {
					self.maybe_trigger_pad(pad_idx, pos, data1, &mut events);
				}
			}
			return events;
		}

		if msg.len() < 3 {
			return events;
		}
		let data2 = msg[2];

		match status {
			// Channel 10 Note On / Note Off -> Pads (Bank A: 36..=43, Bank B: 44..=51)
			0x99 | 0x89 => {
				let pressed = status == 0x99 && data2 > 0;
				if let Some((bank, pad_idx, pos)) = pad_note_info(data1) {
					if self.bank != bank {
						self.bank = bank;
						events.push(MiniLabEvent::BankChanged { bank });
					}
					if pressed {
						self.held_pads[pos as usize] = true;
						self.active_pads[pos as usize] = false;
						self.active_shift_encoders[pad_idx as usize] = false;
						self.last_held_pad = Some((pad_idx, pos));
						self.maybe_trigger_pad(pad_idx, pos, data2, &mut events);
					} else {
						self.held_pads[pos as usize] = false;
						if self.last_held_pad == Some((pad_idx, pos)) {
							self.last_held_pad = None;
						}
						if std::mem::take(&mut self.active_shift_encoders[pad_idx as usize]) {
							events.push(MiniLabEvent::EncoderPress { index: pad_idx, pressed: false });
						}
						if std::mem::take(&mut self.active_pads[pos as usize]) {
							events.push(MiniLabEvent::Pad { position: pos, pressed: false });
						}
					}
				}
			}

			// Channel 10 Polyphonic Aftertouch -> continuous per-pad pressure
			0xA9 => {
				if let Some((bank, pad_idx, pos)) = pad_note_info(data1) {
					if self.bank != bank {
						self.bank = bank;
						events.push(MiniLabEvent::BankChanged { bank });
					}
					if self.held_pads[pos as usize] {
						self.maybe_trigger_pad(pad_idx, pos, data2, &mut events);
					}
				}
			}

			// Channel 1 Note On / Note Off -> 25 Mini-Keys (C3..=C5: 48..=72)
			0x90 | 0x80 => {
				if (PIANO_KEY_NOTE_START..PIANO_KEY_NOTE_START + PIANO_KEY_COUNT).contains(&data1) {
					let pressed = status == 0x90 && data2 > 0;
					events.push(MiniLabEvent::PianoKey {
						key: data1 - PIANO_KEY_NOTE_START,
						pressed,
					});
				}
			}

			// Control Change on any channel -> Encoders, Faders (DAW + Arturia mode), Main Encoder, Shift
			0xB0..=0xBF => {
				if data1 == SHIFT_CC {
					let held = data2 > 0;
					if self.shift_held != held {
						self.shift_held = held;
						events.push(MiniLabEvent::Shift { held });
					}
				} else if data1 == MAIN_ENCODER_TURN_CC {
					let ticks = decode_relative_ticks(data2);
					if ticks != 0 {
						events.push(MiniLabEvent::MainEncoderRotate { ticks });
					}
				} else if data1 == MAIN_ENCODER_CLICK_CC {
					events.push(MiniLabEvent::MainEncoderClick { pressed: data2 > 0 });
				} else if let Some(index) = ENCODER_CCS.iter().position(|&cc| cc == data1) {
					let value = data2.min(127);
					let prev = self.last_encoder_values[index];
					if prev != Some(value) {
						self.last_encoder_values[index] = Some(value);
						let ticks = prev.map(|p| (value as i16) - (p as i16)).unwrap_or(0);
						events.push(MiniLabEvent::EncoderRotate {
							index: index as u8,
							ticks,
							value,
						});
					}
				} else if let Some(index) = FADER_CCS
					.iter()
					.position(|&cc| cc == data1)
					.or_else(|| ARTURIA_FADER_CCS.iter().position(|&cc| cc == data1))
				{
					events.push(MiniLabEvent::Fader {
						index: index as u8,
						value: data2.min(127),
					});
				}
			}

			_ => {}
		}

		events
	}
}

/// Decode Arturia 64-centered relative CC value into signed ticks.
pub fn decode_relative_ticks(value: u8) -> i16 {
	(value as i16) - 64
}

/// SysEx message to enter Arturia MiniLab 3 DAW mode.
pub fn encode_enter_daw_mode() -> Vec<u8> {
	let mut msg = Vec::with_capacity(12);
	msg.extend_from_slice(&SYSEX_HEADER);
	msg.extend_from_slice(&[0x02, 0x02, 0x40, 0x6A, 0x21, SYSEX_END]);
	msg
}

/// SysEx message to exit Arturia MiniLab 3 DAW mode cleanly.
pub fn encode_exit_daw_mode() -> Vec<u8> {
	let mut msg = Vec::with_capacity(12);
	msg.extend_from_slice(&SYSEX_HEADER);
	msg.extend_from_slice(&[0x02, 0x02, 0x40, 0x6A, 0x20, SYSEX_END]);
	msg
}

/// SysEx message to set a single RGB pad LED (pad_index 0..8, 7-bit RGB 0..=127).
pub fn encode_pad_rgb(_bank: PadBank, pad_index: u8, r: u8, g: u8, b: u8) -> Option<Vec<u8>> {
	if pad_index >= 8 {
		return None;
	}
	let pad_id = PAD_LED_IDS[pad_index as usize];
	let mut msg = Vec::with_capacity(14);
	msg.extend_from_slice(&SYSEX_HEADER);
	msg.extend_from_slice(&[0x02, 0x02, 0x16, pad_id, r.min(127), g.min(127), b.min(127), SYSEX_END]);
	Some(msg)
}

/// Convert 8-bit RGB (0..=255) to 7-bit RGB (0..=127) scaled by brightness (0..=100).
pub fn rgb8_to_rgb7(r: u8, g: u8, b: u8, brightness: u8) -> (u8, u8, u8) {
	let scale = brightness.min(100) as u32;
	let convert = |c: u8| -> u8 { ((c as u32 * 127 * scale) / (255 * 100)).min(127) as u8 };
	(convert(r), convert(g), convert(b))
}

fn sanitize_oled_ascii(text: &str) -> Vec<u8> {
	text.chars()
		.take(31)
		.map(|c| if c.is_ascii() && !c.is_ascii_control() { c as u8 } else { b'?' })
		.collect()
}

/// SysEx message to write 2-line text and optional progress bar (0..=127) to the 128x64 OLED.
pub fn encode_oled(line1: &str, line2: &str, progress: Option<u8>, persistent: bool) -> Vec<u8> {
	let l1 = sanitize_oled_ascii(line1);
	let l2 = sanitize_oled_ascii(line2);
	let autohide = if persistent { 0x01 } else { 0x02 };

	let mut msg = Vec::with_capacity(28 + l1.len() + l2.len());
	msg.extend_from_slice(&SYSEX_HEADER);
	msg.extend_from_slice(&[0x04, 0x02, 0x60]);

	if let Some(value) = progress {
		// Fader/progress bar layout
		msg.extend_from_slice(&[0x1F, 0x04, autohide, value.min(127), 0x00, 0x00]);
	} else {
		// Standard two-line layout (autohide: 0x01 = stay, 0x02 = transient)
		msg.extend_from_slice(&[0x1F, 0x02, autohide, 0x00]);
	}

	msg.push(0x01);
	msg.extend_from_slice(&l1);
	msg.push(0x00);
	msg.push(0x02);
	msg.extend_from_slice(&l2);
	msg.push(0x00);
	msg.push(SYSEX_END);
	msg
}

/// Parse `#RRGGBB` or `RRGGBB` into 8-bit RGB.
pub fn parse_hex_colour(hex: &str) -> Option<(u8, u8, u8)> {
	let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
	if s.len() != 6 {
		return None;
	}
	let r = u8::from_str_radix(&s[0..2], 16).ok()?;
	let g = u8::from_str_radix(&s[2..4], 16).ok()?;
	let b = u8::from_str_radix(&s[4..6], 16).ok()?;
	Some((r, g, b))
}

/// Extract average RGB colour from an image data URI (`data:image/...;base64,...`).
pub fn extract_dominant_rgb(data_uri: &str) -> Option<(u8, u8, u8)> {
	let (_, b64) = data_uri.split_once(',')?;
	let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
	let img = image::load_from_memory(&bytes).ok()?;
	Some(extract_average_rgb(&img))
}

pub fn extract_average_rgb(img: &image::DynamicImage) -> (u8, u8, u8) {
	let (mut r_sum, mut g_sum, mut b_sum, mut weight) = (0u64, 0u64, 0u64, 0u64);
	for (_, _, pixel) in img.pixels() {
		let a = pixel[3] as u64;
		if a == 0 {
			continue;
		}
		r_sum += pixel[0] as u64 * a;
		g_sum += pixel[1] as u64 * a;
		b_sum += pixel[2] as u64 * a;
		weight += a;
	}
	if weight == 0 {
		return (0, 0, 0);
	}
	((r_sum / weight) as u8, (g_sum / weight) as u8, (b_sum / weight) as u8)
}

#[cfg(test)]
mod tests {
	use super::*;
	use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
	use std::io::Cursor;

	#[test]
	fn daw_mode_sysex_encoding() {
		assert_eq!(encode_enter_daw_mode(), vec![0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x02, 0x02, 0x40, 0x6A, 0x21, 0xF7]);
		assert_eq!(encode_exit_daw_mode(), vec![0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x02, 0x02, 0x40, 0x6A, 0x20, 0xF7]);
	}

	#[test]
	fn pad_rgb_sysex_encoding_and_clamping() {
		let a0 = encode_pad_rgb(PadBank::A, 0, 200, 64, 0).unwrap();
		assert_eq!(a0, vec![0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x02, 0x02, 0x16, 0x04, 127, 64, 0, 0xF7]);

		let b7 = encode_pad_rgb(PadBank::B, 7, 10, 20, 30).unwrap();
		assert_eq!(b7, vec![0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x02, 0x02, 0x16, 0x0B, 10, 20, 30, 0xF7]);

		assert!(encode_pad_rgb(PadBank::A, 8, 127, 127, 127).is_none());
	}

	#[test]
	fn oled_sysex_encoding_text_and_progress() {
		let persistent = encode_oled("MiniDeck", "Default", None, true);
		assert_eq!(
			persistent,
			vec![
				0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x04, 0x02, 0x60, 0x1F, 0x02, 0x01, 0x00, 0x01, b'M', b'i', b'n', b'i', b'D', b'e', b'c', b'k', 0x00, 0x02, b'D', b'e', b'f', b'a', b'u', b'l', b't', 0x00, 0xF7
			]
		);

		let with_bar = encode_oled("Fader 1", "50%", Some(64), false);
		assert!(with_bar.starts_with(&[0xF0, 0x00, 0x20, 0x6B, 0x7F, 0x42, 0x04, 0x02, 0x60, 0x1F, 0x04, 0x02, 64, 0x00, 0x00, 0x01]));
		assert_eq!(*with_bar.last().unwrap(), 0xF7);
	}

	#[test]
	fn shift_pad_routes_to_encoder_press() {
		let mut state = ProtocolState::new();

		// Normal pad 1 press -> Pad position 0
		assert_eq!(state.decode_message(&[0x99, 36, 100]), vec![MiniLabEvent::Pad { position: 0, pressed: true }]);

		// Hold Shift
		assert_eq!(state.decode_message(&[0xB0, SHIFT_CC, 127]), vec![MiniLabEvent::Shift { held: true }]);

		// Pad 3 (Bank A) while Shift held -> EncoderPress index 2
		assert_eq!(state.decode_message(&[0x99, 38, 120]), vec![MiniLabEvent::EncoderPress { index: 2, pressed: true }]);
		assert_eq!(state.decode_message(&[0x89, 38, 0]), vec![MiniLabEvent::EncoderPress { index: 2, pressed: false }]);

		// Pad 1 (Bank B, note 44) while Shift held -> BankChanged(B) + EncoderPress index 0
		assert_eq!(
			state.decode_message(&[0x99, 44, 127]),
			vec![MiniLabEvent::BankChanged { bank: PadBank::B }, MiniLabEvent::EncoderPress { index: 0, pressed: true }]
		);

		// Release Shift -> normal Bank B pad position 8
		assert_eq!(state.decode_message(&[0xB0, SHIFT_CC, 0]), vec![MiniLabEvent::Shift { held: false }]);
		assert_eq!(state.decode_message(&[0x99, 44, 100]), vec![MiniLabEvent::Pad { position: 8, pressed: true }]);
	}

	#[test]
	fn pad_velocity_threshold_filters_light_taps() {
		let mut state = ProtocolState::new();
		state.pad_velocity_threshold = 60;

		// Below threshold -> ignored on press and release
		assert!(state.decode_message(&[0x99, 36, 40]).is_empty());
		assert!(state.decode_message(&[0x89, 36, 0]).is_empty());

		// At threshold -> triggers press and release
		assert_eq!(state.decode_message(&[0x99, 36, 60]), vec![MiniLabEvent::Pad { position: 0, pressed: true }]);
		assert_eq!(state.decode_message(&[0x89, 36, 0]), vec![MiniLabEvent::Pad { position: 0, pressed: false }]);

		// Shift released before pad released still releases EncoderPress cleanly
		assert_eq!(state.decode_message(&[0xB0, SHIFT_CC, 127]), vec![MiniLabEvent::Shift { held: true }]);
		assert_eq!(state.decode_message(&[0x99, 37, 90]), vec![MiniLabEvent::EncoderPress { index: 1, pressed: true }]);
		assert_eq!(state.decode_message(&[0xB0, SHIFT_CC, 0]), vec![MiniLabEvent::Shift { held: false }]);
		assert_eq!(state.decode_message(&[0x89, 37, 0]), vec![MiniLabEvent::EncoderPress { index: 1, pressed: false }]);

		// Per-pad override beats global threshold in both directions
		state.pad_velocity_overrides[0] = 100;
		state.pad_velocity_overrides[1] = 20;
		assert!(state.decode_message(&[0x99, 36, 80]).is_empty());
		assert_eq!(state.decode_message(&[0x99, 36, 100]), vec![MiniLabEvent::Pad { position: 0, pressed: true }]);
		assert_eq!(state.decode_message(&[0x89, 36, 0]), vec![MiniLabEvent::Pad { position: 0, pressed: false }]);
		assert_eq!(state.decode_message(&[0x99, 37, 25]), vec![MiniLabEvent::Pad { position: 1, pressed: true }]);
		assert_eq!(state.decode_message(&[0x89, 37, 0]), vec![MiniLabEvent::Pad { position: 1, pressed: false }]);

		// Continuous Polyphonic Aftertouch (0xA9) triggers a held pad once pressure crosses threshold (once only)
		assert!(state.decode_message(&[0x99, 36, 40]).is_empty());
		assert!(state.decode_message(&[0xA9, 36, 90]).is_empty());
		assert_eq!(state.decode_message(&[0xA9, 36, 105]), vec![MiniLabEvent::Pad { position: 0, pressed: true }]);
		assert!(state.decode_message(&[0xA9, 36, 127]).is_empty());
		assert_eq!(state.decode_message(&[0x89, 36, 0]), vec![MiniLabEvent::Pad { position: 0, pressed: false }]);

		// Continuous Channel Pressure (0xD9, 2-byte) also triggers the held pad once pressure crosses threshold
		assert!(state.decode_message(&[0x99, 36, 30]).is_empty());
		assert!(state.decode_message(&[0xD9, 80]).is_empty());
		assert_eq!(state.decode_message(&[0xD9, 100]), vec![MiniLabEvent::Pad { position: 0, pressed: true }]);
		assert!(state.decode_message(&[0xD9, 120]).is_empty());
		assert_eq!(state.decode_message(&[0x89, 36, 0]), vec![MiniLabEvent::Pad { position: 0, pressed: false }]);
	}

	#[test]
	fn decode_encoders_faders_main_and_piano() {
		let mut state = ProtocolState::new();
		assert_eq!(state.decode_message(&[0xB0, 86, 60]), vec![MiniLabEvent::EncoderRotate { index: 0, ticks: 0, value: 60 }]);
		assert_eq!(state.decode_message(&[0xB0, 86, 62]), vec![MiniLabEvent::EncoderRotate { index: 0, ticks: 2, value: 62 }]);
		assert_eq!(state.decode_message(&[0xB0, 86, 59]), vec![MiniLabEvent::EncoderRotate { index: 0, ticks: -3, value: 59 }]);
		assert_eq!(state.decode_message(&[0xB0, 117, 10]), vec![MiniLabEvent::EncoderRotate { index: 7, ticks: 0, value: 10 }]);
		assert_eq!(state.decode_message(&[0xB0, 14, 100]), vec![MiniLabEvent::Fader { index: 0, value: 100 }]);
		assert_eq!(state.decode_message(&[0xB0, 31, 0]), vec![MiniLabEvent::Fader { index: 3, value: 0 }]);
		assert_eq!(state.decode_message(&[0xB0, 82, 64]), vec![MiniLabEvent::Fader { index: 0, value: 64 }]);
		assert_eq!(state.decode_message(&[0xBF, 17, 127]), vec![MiniLabEvent::Fader { index: 3, value: 127 }]);
		assert_eq!(state.decode_message(&[0xB0, 28, 65]), vec![MiniLabEvent::MainEncoderRotate { ticks: 1 }]);
		assert_eq!(state.decode_message(&[0xB0, 118, 127]), vec![MiniLabEvent::MainEncoderClick { pressed: true }]);
		assert_eq!(state.decode_message(&[0x90, 48, 90]), vec![MiniLabEvent::PianoKey { key: 0, pressed: true }]);
		assert_eq!(state.decode_message(&[0x90, 72, 0]), vec![MiniLabEvent::PianoKey { key: 24, pressed: false }]);
	}

	#[test]
	fn hex_and_image_rgb_extraction() {
		assert_eq!(parse_hex_colour("#FF8000"), Some((255, 128, 0)));
		assert_eq!(parse_hex_colour("00ff44"), Some((0, 255, 68)));
		assert_eq!(parse_hex_colour("invalid"), None);
		assert_eq!(rgb8_to_rgb7(255, 128, 0, 100), (127, 63, 0));
		assert_eq!(rgb8_to_rgb7(255, 255, 255, 50), (63, 63, 63));

		let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([20, 180, 240])));
		let mut buf = Vec::new();
		img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Bmp).unwrap();
		let uri = format!("data:image/bmp;base64,{}", base64::engine::general_purpose::STANDARD.encode(&buf));
		assert_eq!(extract_dominant_rgb(&uri), Some((20, 180, 240)));
	}

	#[test]
	fn backward_compatible_profile_deserialization() {
		let legacy_json = serde_json::json!({
			"id": "Default",
			"keys": [null, null],
			"sliders": [null],
			"infobars": []
		});
		let profile: crate::shared::Profile = serde_json::from_value(legacy_json).unwrap();
		assert_eq!(profile.id, "Default");
		assert!(profile.faders.is_empty());
		assert!(profile.piano_keys.is_empty());

		let fader_json = serde_json::json!({
			"mode": { "type": "AppVolume", "process_name": "spotify.exe" },
			"label": "Spotify"
		});
		let binding: crate::shared::FaderBinding = serde_json::from_value(fader_json).unwrap();
		assert!(binding.soft_takeover);
		assert_eq!(binding.label, "Spotify");
		assert_eq!(
			binding.mode,
			crate::shared::FaderMode::AppVolume {
				process_name: "spotify.exe".to_owned()
			}
		);
	}
}

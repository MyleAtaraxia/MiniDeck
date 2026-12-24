use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

const HUD_LABEL: &str = "hud";
const HUD_BOTTOM_MARGIN: i32 = 48;

fn position_hud(window: &WebviewWindow) {
	let monitor = window.primary_monitor().ok().flatten().or_else(|| window.current_monitor().ok().flatten());
	let Some(monitor) = monitor else {
		return;
	};
	let mon_pos = monitor.position();
	let mon_size = monitor.size();
	let win_size = window.outer_size().unwrap_or(PhysicalSize::new(720, 150));

	let x = mon_pos.x + (mon_size.width as i32 - win_size.width as i32) / 2;
	let y = mon_pos.y + mon_size.height as i32 - win_size.height as i32 - HUD_BOTTOM_MARGIN;
	let _ = window.set_position(PhysicalPosition::new(x, y));
}

pub fn init_hud(app: &AppHandle) {
	if let Some(window) = app.get_webview_window(HUD_LABEL) {
		let _ = window.set_ignore_cursor_events(true);
		position_hud(&window);
	}
}

#[tauri::command]
pub fn show_hud(app: AppHandle) {
	if let Some(window) = app.get_webview_window(HUD_LABEL) {
		let _ = window.set_ignore_cursor_events(true);
		position_hud(&window);
		let _ = window.show();
	}
}

#[tauri::command]
pub fn hide_hud(app: AppHandle) {
	if let Some(window) = app.get_webview_window(HUD_LABEL) {
		let _ = window.hide();
	}
}

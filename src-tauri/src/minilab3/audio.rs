#[cfg(windows)]
mod platform {
	use std::collections::BTreeSet;
	use std::path::Path;

	use anyhow::{Result, anyhow};
	use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE};
	use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
	use windows::Win32::Media::Audio::{
		EDataFlow, IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eConsole, eRender,
	};
	use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
	use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
	use windows::core::{Interface, PWSTR};

	struct ComGuard {
		should_uninit: bool,
	}

	impl ComGuard {
		fn init() -> Result<Self> {
			let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
			if hr.is_ok() {
				Ok(Self { should_uninit: true })
			} else if hr == RPC_E_CHANGED_MODE {
				Ok(Self { should_uninit: false })
			} else {
				Err(anyhow!("CoInitializeEx failed: {hr:?}"))
			}
		}
	}

	impl Drop for ComGuard {
		fn drop(&mut self) {
			if self.should_uninit {
				unsafe { CoUninitialize() };
			}
		}
	}

	struct HandleGuard(HANDLE);

	impl Drop for HandleGuard {
		fn drop(&mut self) {
			if !self.0.is_invalid() {
				unsafe {
					let _ = CloseHandle(self.0);
				}
			}
		}
	}

	fn default_device(flow: EDataFlow) -> Result<IMMDevice> {
		unsafe {
			let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
			Ok(enumerator.GetDefaultAudioEndpoint(flow, eConsole)?)
		}
	}

	fn endpoint_volume(flow: EDataFlow) -> Result<IAudioEndpointVolume> {
		let device = default_device(flow)?;
		unsafe { Ok(device.Activate(CLSCTX_ALL, None)?) }
	}

	fn process_exe_name(pid: u32) -> Option<String> {
		if pid == 0 {
			return None;
		}
		let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
		let _guard = HandleGuard(handle);
		let mut buf = vec![0u16; 1024];
		let mut len = buf.len() as u32;
		unsafe {
			QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
		}
		let path_str = String::from_utf16_lossy(&buf[..len as usize]);
		Path::new(&path_str).file_name().map(|n| n.to_string_lossy().into_owned())
	}

	pub fn get_endpoint_volume(flow: EDataFlow) -> Result<f32> {
		let _com = ComGuard::init()?;
		let endpoint = endpoint_volume(flow)?;
		Ok(unsafe { endpoint.GetMasterVolumeLevelScalar()? })
	}

	pub fn set_endpoint_volume(flow: EDataFlow, level: f32) -> Result<()> {
		let _com = ComGuard::init()?;
		let endpoint = endpoint_volume(flow)?;
		unsafe { endpoint.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null())? };
		Ok(())
	}

	pub fn get_master_volume() -> Result<f32> {
		get_endpoint_volume(eRender)
	}

	pub fn set_master_volume(level: f32) -> Result<()> {
		set_endpoint_volume(eRender, level)
	}

	pub fn get_mic_volume() -> Result<f32> {
		get_endpoint_volume(eCapture)
	}

	pub fn set_mic_volume(level: f32) -> Result<()> {
		set_endpoint_volume(eCapture, level)
	}

	pub fn get_app_volume(process_name: &str) -> Result<Option<f32>> {
		let _com = ComGuard::init()?;
		let device = default_device(eRender)?;
		let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
		let enumerator = unsafe { manager.GetSessionEnumerator()? };
		let count = unsafe { enumerator.GetCount()? };

		for i in 0..count {
			let Ok(control) = (unsafe { enumerator.GetSession(i) }) else { continue };
			let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
			let Ok(pid) = (unsafe { control2.GetProcessId() }) else { continue };
			let Some(exe) = process_exe_name(pid) else { continue };
			if exe.eq_ignore_ascii_case(process_name) {
				if let Ok(simple) = control.cast::<ISimpleAudioVolume>() {
					return Ok(Some(unsafe { simple.GetMasterVolume()? }));
				}
			}
		}

		Ok(None)
	}

	pub fn set_app_volume(process_name: &str, level: f32) -> Result<bool> {
		let _com = ComGuard::init()?;
		let device = default_device(eRender)?;
		let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
		let enumerator = unsafe { manager.GetSessionEnumerator()? };
		let count = unsafe { enumerator.GetCount()? };
		let clamped = level.clamp(0.0, 1.0);
		let mut matched = false;

		for i in 0..count {
			let Ok(control) = (unsafe { enumerator.GetSession(i) }) else { continue };
			let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
			let Ok(pid) = (unsafe { control2.GetProcessId() }) else { continue };
			let Some(exe) = process_exe_name(pid) else { continue };
			if exe.eq_ignore_ascii_case(process_name) {
				if let Ok(simple) = control.cast::<ISimpleAudioVolume>() {
					unsafe { simple.SetMasterVolume(clamped, std::ptr::null())? };
					matched = true;
				}
			}
		}

		Ok(matched)
	}

	pub fn list_audio_sessions() -> Result<Vec<String>> {
		let _com = ComGuard::init()?;
		let device = default_device(eRender)?;
		let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
		let enumerator = unsafe { manager.GetSessionEnumerator()? };
		let count = unsafe { enumerator.GetCount()? };
		let mut names = BTreeSet::new();

		for i in 0..count {
			let Ok(control) = (unsafe { enumerator.GetSession(i) }) else { continue };
			let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
			let Ok(pid) = (unsafe { control2.GetProcessId() }) else { continue };
			if let Some(exe) = process_exe_name(pid) {
				names.insert(exe);
			}
		}

		Ok(names.into_iter().collect())
	}
}

#[cfg(not(windows))]
mod platform {
	use anyhow::Result;

	pub fn get_master_volume() -> Result<f32> {
		Ok(0.0)
	}

	pub fn set_master_volume(_level: f32) -> Result<()> {
		Ok(())
	}

	pub fn get_mic_volume() -> Result<f32> {
		Ok(0.0)
	}

	pub fn set_mic_volume(_level: f32) -> Result<()> {
		Ok(())
	}

	pub fn get_app_volume(_process_name: &str) -> Result<Option<f32>> {
		Ok(None)
	}

	pub fn set_app_volume(_process_name: &str, _level: f32) -> Result<bool> {
		Ok(false)
	}

	pub fn list_audio_sessions() -> Result<Vec<String>> {
		Ok(Vec::new())
	}
}

pub use platform::{get_app_volume, get_master_volume, get_mic_volume, list_audio_sessions, set_app_volume, set_master_volume, set_mic_volume};

#[cfg(all(test, windows))]
mod tests {
	use super::*;

	#[test]
	fn wasapi_smoke_master_volume_and_sessions() {
		match get_master_volume() {
			Ok(vol) => assert!((0.0..=1.0).contains(&vol), "master volume out of range: {vol}"),
			Err(err) => eprintln!("no default render audio endpoint available in test env: {err}"),
		}

		match list_audio_sessions() {
			Ok(sessions) => {
				let mut sorted = sessions.clone();
				sorted.sort();
				sorted.dedup();
				assert_eq!(sessions, sorted);
			}
			Err(err) => eprintln!("audio session enumeration unavailable in test env: {err}"),
		}
	}
}

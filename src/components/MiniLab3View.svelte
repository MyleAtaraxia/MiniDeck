<script lang="ts">
	import type { Action } from "$lib/Action";
	import type { ActionInstance } from "$lib/ActionInstance";
	import type { Context } from "$lib/Context";
	import type { DeviceInfo } from "$lib/DeviceInfo";
	import type { FaderBinding, FaderMode } from "$lib/FaderBinding";
	import type { Profile } from "$lib/Profile";
	import type { CopiedItem } from "$lib/propertyInspector";

	import Key from "./Key.svelte";

	import { inspectedInstance, inspectedParentAction } from "$lib/propertyInspector";

	import { invoke } from "@tauri-apps/api/core";
	import { listen, type UnlistenFn } from "@tauri-apps/api/event";
	import { onDestroy, onMount } from "svelte";

	export let device: DeviceInfo;
	export let profile: Profile;
	export let selectedDevice: string;

	type MiniLab3Status =
		| { state: "Connected" }
		| { state: "Disconnected" }
		| { state: "Busy"; reason: string }
		| { state: "Paused" };

	type OledUpdateEvent = {
		line1: string;
		line2: string;
		progress: number | null;
	};

	type BankChangedEvent = {
		bank: string;
	};

	type UpdateStateEvent = { context: string; contents: ActionInstance | null };
	type InstanceRequest = () => Promise<ActionInstance | null>;

	let status: MiniLab3Status = { state: "Disconnected" };
	let pausePending = false;

	let oled: OledUpdateEvent = { line1: "MiniDeck", line2: profile.id, progress: null };
	let activeBank: "A" | "B" = "A";

	// Fader editor state
	let selectedFader: number | null = null;
	let faderModeType: FaderMode["type"] = "MasterVolume";
	let faderProcessName = "";
	let faderEncoderPosition = 0;
	let faderSensitivity = 1;
	let faderSoftTakeover = true;
	let faderLabel = "";
	let audioSessions: string[] = [];
	let audioSessionsUnavailable = false;
	let faderError: string | null = null;
	let faderSaving = false;

	// Piano strip state
	let pianoEditMode: "override" | "global" = "override";
	let globalPianoKeys: (ActionInstance | null)[] = Array(25).fill(null);
	let globalPianoUnavailable = false;
	let selectedPianoKey: number | null = null;
	let pianoError: string | null = null;
	let dropNotice: string | null = null;
	let dropNoticeTimer: ReturnType<typeof setTimeout> | null = null;

	function showDropNotice(message: string) {
		dropNotice = message;
		if (dropNoticeTimer) clearTimeout(dropNoticeTimer);
		dropNoticeTimer = setTimeout(() => (dropNotice = null), 3000);
	}

	const NOTE_NAMES = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
	const BLACK_SEMITONES = new Set([1, 3, 6, 8, 10]);

	type PianoKeyDef = {
		index: number;
		name: string;
		isBlack: boolean;
		whiteIndex: number;
	};

	const PIANO_KEYS: PianoKeyDef[] = (() => {
		const keys: PianoKeyDef[] = [];
		let whiteIndex = 0;
		for (let i = 0; i < 25; i++) {
			const semitone = i % 12;
			const octave = 3 + Math.floor(i / 12);
			const isBlack = BLACK_SEMITONES.has(semitone);
			keys.push({
				index: i,
				name: `${NOTE_NAMES[semitone]}${octave}`,
				isBlack,
				whiteIndex: isBlack ? whiteIndex - 1 : whiteIndex,
			});
			if (!isBlack) whiteIndex++;
		}
		return keys;
	})();

	const WHITE_KEYS = PIANO_KEYS.filter((k) => !k.isBlack);
	const BLACK_KEYS = PIANO_KEYS.filter((k) => k.isBlack);

	const unlisteners: UnlistenFn[] = [];
	let destroyed = false;

	function registerUnlisten(fn: UnlistenFn) {
		if (destroyed) {
			fn();
		} else {
			unlisteners.push(fn);
		}
	}

	onMount(async () => {
		try {
			const nextStatus = await invoke<MiniLab3Status>("get_minilab3_status");
			if (!destroyed) status = nextStatus;
		} catch {}

		if (!destroyed) await loadGlobalPianoKeys();

		const onLedUpdated = () => {
			profile = profile;
		};
		window.addEventListener("minilab3-led-updated", onLedUpdated);
		registerUnlisten(() => window.removeEventListener("minilab3-led-updated", onLedUpdated));

		registerUnlisten(
			await listen<MiniLab3Status>("minilab3_status", ({ payload }) => {
				status = payload;
			}),
		);
		registerUnlisten(
			await listen<OledUpdateEvent>("minilab3_oled_update", ({ payload }) => {
				oled = payload;
			}),
		);
		registerUnlisten(
			await listen<BankChangedEvent>("minilab3_bank_changed", ({ payload }) => {
				activeBank = payload.bank === "B" ? "B" : "A";
			}),
		);
	});

	onDestroy(() => {
		destroyed = true;
		if (dropNoticeTimer) clearTimeout(dropNoticeTimer);
		for (const unlisten of unlisteners) unlisten();
	});

	$: if (profile && oled.line1 === "MiniDeck" && oled.progress === null) {
		oled = { ...oled, line2: profile.id };
	}

	async function togglePause() {
		pausePending = true;
		try {
			status = await invoke<MiniLab3Status>("set_minilab3_paused", { paused: status.state !== "Paused" });
		} finally {
			pausePending = false;
		}
	}

	async function withLatestState(destination: Context, request: InstanceRequest): Promise<ActionInstance | null> {
		const target = `${destination.device}.${destination.profile}.${destination.controller}.${destination.position}.0`;
		let latest: ActionInstance | null = null;

		const unlisten = await listen<UpdateStateEvent>("update_state", ({ payload }) => {
			if (payload.context == target) latest = payload.contents;
		});

		try {
			const response = await request();
			return response && latest ? latest : response;
		} finally {
			unlisten();
		}
	}

	function slotArrayFor(controller: string): (ActionInstance | null)[] {
		if (controller === "Encoder") return profile.sliders;
		if (controller === "Infobar") return profile.infobars;
		if (controller === "PianoKey") {
			if (!profile.piano_keys) profile.piano_keys = Array(device.piano_keys || 25).fill(null);
			return profile.piano_keys;
		}
		return profile.keys;
	}

	function handleDragStart({ dataTransfer }: DragEvent, controller: string, position: number) {
		if (!dataTransfer) return;
		dataTransfer.effectAllowed = "move";
		dataTransfer.setData("controller", controller);
		dataTransfer.setData("position", position.toString());
	}

	function handleDragOver(event: DragEvent) {
		event.preventDefault();
		if (!event.dataTransfer) return;
		if (event.dataTransfer.types.includes("action")) event.dataTransfer.dropEffect = "copy";
		else if (event.dataTransfer.types.includes("controller")) event.dataTransfer.dropEffect = "move";
	}

	async function handleDrop({ dataTransfer }: DragEvent, controller: string, position: number) {
		const context: Context = { device: device.id, profile: profile.id, controller, position };
		const array = slotArrayFor(controller);
		if (dataTransfer?.getData("action")) {
			const action: Action = JSON.parse(dataTransfer.getData("action"));
			if (array[position]) {
				showDropNotice("Slot already has an action — right-click to delete it first.");
				return;
			}
			const create: InstanceRequest = () => invoke("create_instance", { context, action });
			const created = await withLatestState(context, create);
			if (!created) {
				showDropNotice(
					controller === "Encoder"
						? `"${action.name}" does not support Rotary Encoders (dial actions only).`
						: `"${action.name}" is not compatible with this control.`,
				);
				return;
			}
			array[position] = created;
			profile = profile;
			$inspectedInstance = created.context;
		} else if (dataTransfer?.getData("controller")) {
			const oldController = dataTransfer.getData("controller");
			const oldArray = slotArrayFor(oldController);
			const oldPosition = parseInt(dataTransfer.getData("position"), 10);
			const source: Context = { device: device.id, profile: profile.id, controller: oldController, position: oldPosition };
			const move: InstanceRequest = () => invoke("move_instance", { source, destination: context, retain: false });
			const response = await withLatestState(context, move);
			if (response) {
				array[position] = response;
				oldArray[oldPosition] = null;
				profile = profile;
				$inspectedInstance = response.context;
			}
		}
	}

	async function handlePaste(item: CopiedItem, destination: Context) {
		const array = slotArrayFor(destination.controller);
		if (item.type === "action") {
			if (array[destination.position]) return;
			const create: InstanceRequest = () => invoke("create_instance", { context: destination, action: item.action });
			array[destination.position] = await withLatestState(destination, create);
			profile = profile;
			return;
		}

		const move: InstanceRequest = () => invoke("move_instance", { source: item.source, destination, retain: true });
		const response = await withLatestState(destination, move);
		if (response) {
			array[destination.position] = response;
			profile = profile;
		}
	}

	// Faders
	function faderSummary(binding: FaderBinding | null | undefined): string {
		if (!binding) return "Unbound";
		switch (binding.mode.type) {
			case "MasterVolume":
				return "Master Vol";
			case "AppVolume":
				return binding.mode.process_name ? `App: ${binding.mode.process_name}` : "App Vol";
			case "MicVolume":
				return "Mic Vol";
			case "DialAdapter":
				return `Dial E${binding.mode.encoder_position + 1}`;
		}
	}

	async function refreshAudioSessions() {
		try {
			audioSessions = await invoke<string[]>("get_audio_sessions");
			audioSessionsUnavailable = false;
		} catch {
			audioSessions = [];
			audioSessionsUnavailable = true;
		}
	}

	function openFaderEditor(index: number) {
		if (selectedFader === index) {
			selectedFader = null;
			return;
		}
		selectedFader = index;
		faderError = null;
		const existing = profile.faders?.[index] ?? null;
		if (existing) {
			faderModeType = existing.mode.type;
			faderProcessName = existing.mode.type === "AppVolume" ? existing.mode.process_name : "";
			faderEncoderPosition = existing.mode.type === "DialAdapter" ? existing.mode.encoder_position : 0;
			faderSensitivity = existing.mode.type === "DialAdapter" ? existing.mode.sensitivity : 1;
			faderSoftTakeover = existing.soft_takeover;
			faderLabel = existing.label;
		} else {
			faderModeType = "MasterVolume";
			faderProcessName = "";
			faderEncoderPosition = 0;
			faderSensitivity = 1;
			faderSoftTakeover = true;
			faderLabel = `Fader ${index + 1}`;
		}
		if (faderModeType === "AppVolume") {
			refreshAudioSessions();
		}
	}

	async function saveFaderBinding() {
		if (selectedFader === null) return;
		let mode: FaderMode;
		if (faderModeType === "AppVolume") {
			mode = { type: "AppVolume", process_name: faderProcessName.trim() };
		} else if (faderModeType === "DialAdapter") {
			mode = {
				type: "DialAdapter",
				encoder_position: Math.max(0, Math.min(7, Number(faderEncoderPosition) || 0)),
				sensitivity: Math.max(1, Math.min(255, Math.round(Number(faderSensitivity) || 1))),
			};
		} else if (faderModeType === "MicVolume") {
			mode = { type: "MicVolume" };
		} else {
			mode = { type: "MasterVolume" };
		}

		const binding: FaderBinding = {
			mode,
			soft_takeover: faderSoftTakeover,
			label: faderLabel.trim() || `Fader ${selectedFader + 1}`,
		};

		faderSaving = true;
		faderError = null;
		try {
			await invoke("set_fader_binding", {
				device: device.id,
				profile: profile.id,
				position: selectedFader,
				binding,
			});
			if (!profile.faders) profile.faders = Array(device.faders || 4).fill(null);
			profile.faders[selectedFader] = binding;
			profile = profile;
			selectedFader = null;
		} catch (error) {
			faderError = String(error);
		} finally {
			faderSaving = false;
		}
	}

	async function clearFaderBinding() {
		if (selectedFader === null) return;
		faderSaving = true;
		faderError = null;
		try {
			await invoke("set_fader_binding", {
				device: device.id,
				profile: profile.id,
				position: selectedFader,
				binding: null,
			});
			if (!profile.faders) profile.faders = Array(device.faders || 4).fill(null);
			profile.faders[selectedFader] = null;
			profile = profile;
			selectedFader = null;
		} catch (error) {
			faderError = String(error);
		} finally {
			faderSaving = false;
		}
	}

	// Piano keys
	async function loadGlobalPianoKeys() {
		try {
			const keys = await invoke<(ActionInstance | null)[]>("get_global_piano_keys", { device: device.id });
			globalPianoKeys = Array.from({ length: 25 }, (_, i) => keys[i] ?? null);
			globalPianoUnavailable = false;
		} catch {
			globalPianoKeys = Array(25).fill(null);
			globalPianoUnavailable = true;
		}
	}

	function effectivePianoSlot(
		overrides: (ActionInstance | null)[] | undefined,
		globals: (ActionInstance | null)[],
		index: number,
	): { instance: ActionInstance | null; source: "override" | "global" | "none" } {
		const override = overrides?.[index] ?? null;
		if (override) return { instance: override, source: "override" };
		const globalSlot = globals[index] ?? null;
		if (globalSlot) return { instance: globalSlot, source: "global" };
		return { instance: null, source: "none" };
	}

	function selectPianoKey(index: number) {
		selectedPianoKey = index;
		pianoError = null;
		const override = profile.piano_keys?.[index] ?? null;
		const globalSlot = globalPianoKeys[index] ?? null;
		if (pianoEditMode === "override") {
			if (override) {
				$inspectedInstance = override.context;
			} else if (globalSlot) {
				$inspectedInstance = globalSlot.context;
			} else {
				$inspectedInstance = { device: device.id, profile: profile.id, controller: "PianoKey", position: index };
			}
		} else {
			$inspectedInstance = globalSlot ? globalSlot.context : null;
		}
	}

	async function handlePianoDrop(event: DragEvent, index: number) {
		event.preventDefault();
		pianoError = null;
		if (pianoEditMode === "override") {
			await handleDrop(event, "PianoKey", index);
			selectedPianoKey = index;
			return;
		}

		const actionJson = event.dataTransfer?.getData("action");
		if (!actionJson) return;
		try {
			const action: Action = JSON.parse(actionJson);
			const created = await invoke<ActionInstance | null>("set_global_piano_key", {
				device: device.id,
				position: index,
				action,
			});
			if (!created) {
				showDropNotice(`"${action.name}" is not compatible with piano keys.`);
				return;
			}
			globalPianoKeys[index] = created;
			globalPianoKeys = globalPianoKeys;
			selectedPianoKey = index;
			window.dispatchEvent(new CustomEvent("minilab3-global-piano-updated"));
			$inspectedInstance = created.context;
		} catch (error) {
			pianoError = String(error);
		}
	}

	async function clearPianoKey(index: number) {
		pianoError = null;
		try {
			if (pianoEditMode === "override") {
				const override = profile.piano_keys?.[index];
				if (!override) return;
				await invoke("remove_instance", { context: override.context });
				profile.piano_keys[index] = null;
				profile = profile;
				$inspectedInstance = null;
			} else {
				if (!globalPianoKeys[index]) return;
				await invoke("remove_global_piano_key", { device: device.id, position: index });
				globalPianoKeys[index] = null;
				globalPianoKeys = globalPianoKeys;
				window.dispatchEvent(new CustomEvent("minilab3-global-piano-updated"));
				$inspectedInstance = null;
			}
		} catch (error) {
			pianoError = String(error);
		}
	}

	function padLedColour(keys: (ActionInstance | null)[] | undefined, position: number): string | null {
		const slot = keys?.[position];
		if (!slot) return null;
		return slot.states[slot.current_state]?.led_colour ?? null;
	}

	$: bankOffset = activeBank === "A" ? 0 : 8;
	$: oledProgressPct = oled.progress !== null && oled.progress !== undefined ? Math.round((Math.min(127, Math.max(0, oled.progress)) / 127) * 100) : null;
	$: selectedPianoDef = selectedPianoKey !== null ? PIANO_KEYS[selectedPianoKey] : null;
	$: selectedPianoEffective = selectedPianoKey !== null ? effectivePianoSlot(profile.piano_keys, globalPianoKeys, selectedPianoKey) : null;
</script>

<!-- svelte-ignore a11y-click-events-have-key-events a11y-no-static-element-interactions -->
<div
	class="flex flex-col grow px-4 py-2.5 overflow-auto gap-2.5 select-none"
	class:hidden={$inspectedParentAction || selectedDevice != device.id}
	on:click={() => inspectedInstance.set(null)}
>
	{#if dropNotice}
		<div class="px-3 py-1.5 text-xs text-amber-200 bg-amber-900/50 border border-amber-500/40 rounded-lg max-w-5xl w-full mx-auto">
			{dropNotice}
		</div>
	{/if}
	<!-- Top Status Bar -->
	<div class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 bg-neutral-900 border border-neutral-700 rounded-xl">
		<div class="flex items-center gap-2.5">
			<span class="text-sm font-semibold text-neutral-200">{device.name}</span>
			{#if status.state === "Connected"}
				<span class="inline-flex items-center gap-1.5 px-2 py-0.5 text-xs font-medium rounded-full bg-emerald-500/15 text-emerald-300 border border-emerald-500/30">
					<span class="w-1.5 h-1.5 rounded-full bg-emerald-400"></span>
					Connected
				</span>
			{:else if status.state === "Paused"}
				<span class="inline-flex items-center gap-1.5 px-2 py-0.5 text-xs font-medium rounded-full bg-amber-500/15 text-amber-300 border border-amber-500/30">
					<span class="w-1.5 h-1.5 rounded-full bg-amber-400"></span>
					Paused
				</span>
			{:else if status.state === "Busy"}
				<span class="inline-flex items-center gap-1.5 px-2 py-0.5 text-xs font-medium rounded-full bg-orange-500/15 text-orange-300 border border-orange-500/30">
					<span class="w-1.5 h-1.5 rounded-full bg-orange-400"></span>
					Busy: {status.reason}
				</span>
			{:else}
				<span class="inline-flex items-center gap-1.5 px-2 py-0.5 text-xs font-medium rounded-full bg-neutral-700 text-neutral-300 border border-neutral-600">
					<span class="w-1.5 h-1.5 rounded-full bg-neutral-400"></span>
					Disconnected
				</span>
			{/if}
		</div>

		<button
			class="px-3 py-1 text-xs font-medium rounded-lg border transition-colors cursor-pointer disabled:opacity-50 {status.state === 'Paused'
				? 'bg-emerald-600/20 hover:bg-emerald-600/30 text-emerald-200 border-emerald-500/40'
				: 'bg-neutral-800 hover:bg-neutral-700 text-neutral-200 border-neutral-600'}"
			disabled={pausePending}
			on:click|stopPropagation={togglePause}
		>
			{status.state === "Paused" ? "Resume MIDI" : "Pause / Release MIDI"}
		</button>
	</div>

	<!-- Chassis -->
	<div class="flex flex-col gap-3 p-3 bg-neutral-900/90 border border-neutral-700 rounded-2xl shadow-lg max-w-5xl w-full mx-auto">
		<!-- Top Section: OLED + Encoders + Faders -->
		<div class="grid grid-cols-1 lg:grid-cols-[200px_1fr_240px] gap-4 items-stretch">
			<!-- Top-Left: OLED Preview & Main Knob Area -->
			<div class="flex flex-col justify-between p-3 bg-neutral-800/80 border border-neutral-700 rounded-xl gap-3">
				<div class="flex items-center justify-between text-[11px] text-neutral-400 uppercase tracking-wider">
					<span>OLED</span>
					<span class="px-1.5 py-0.5 rounded bg-neutral-700 text-neutral-200 font-semibold">Bank {activeBank}</span>
				</div>

				<div class="flex flex-col justify-center px-3 py-2.5 h-24 bg-black border-2 border-neutral-700 rounded-lg font-mono text-sky-100 shadow-inner">
					<div class="text-xs font-semibold truncate">{oled.line1 || "MiniDeck"}</div>
					<div class="text-[11px] text-sky-300/90 truncate mt-0.5">{oled.line2 || profile.id}</div>
					{#if oledProgressPct !== null}
						<div class="mt-2 h-2 w-full bg-neutral-800 rounded-xs overflow-hidden border border-sky-400/30">
							<div class="h-full bg-sky-300 transition-all duration-75" style={`width: ${oledProgressPct}%;`}></div>
						</div>
					{/if}
				</div>

				<div class="flex items-center justify-between text-[11px] text-neutral-400">
					<span class="truncate" title={profile.id}>Profile: <strong class="text-neutral-200">{profile.id}</strong></span>
				</div>
			</div>

			<!-- Top-Middle: 2x4 Rotary Encoders -->
			<div class="flex flex-col p-3 bg-neutral-800/80 border border-neutral-700 rounded-xl gap-2">
				<div class="flex items-center justify-between text-[11px] text-neutral-400">
					<span class="uppercase tracking-wider font-medium">Encoders (E1–E8)</span>
					<span class="text-neutral-500">Shift + Pad 1–8 clicks E1–E8</span>
				</div>

				<div class="grid grid-cols-4 gap-2 place-items-center my-auto">
					{#each { length: 8 } as _, i}
						<div class="flex flex-col items-center">
							<div class="w-[76px] h-[76px] flex items-center justify-center">
								<Key
									context={{ device: device.id, profile: profile.id, controller: "Encoder", position: i }}
									bind:inslot={profile.sliders[i]}
									on:dragover={handleDragOver}
									on:drop={(event) => handleDrop(event, "Encoder", i)}
									on:dragstart={(event) => handleDragStart(event, "Encoder", i)}
									{handlePaste}
									scale={0.62}
									label={`Encoder E${i + 1}`}
								/>
							</div>
							<span class="text-[10px] font-mono text-neutral-400 -mt-1">E{i + 1}</span>
						</div>
					{/each}
				</div>
			</div>

			<!-- Top-Right: 4 Vertical Faders -->
			<div class="flex flex-col p-3 bg-neutral-800/80 border border-neutral-700 rounded-xl gap-2">
				<div class="flex items-center justify-between text-[11px] text-neutral-400">
					<span class="uppercase tracking-wider font-medium">Faders (F1–F4)</span>
					<span class="text-neutral-500">Click to bind</span>
				</div>

				<div class="grid grid-cols-4 gap-2 grow items-stretch">
					{#each { length: 4 } as _, i}
						{@const binding = profile.faders?.[i] ?? null}
						<button
							type="button"
							class="flex flex-col items-center justify-between p-1.5 rounded-lg border transition-colors cursor-pointer {selectedFader === i
								? 'bg-neutral-700 border-blue-500'
								: 'bg-neutral-900/70 hover:bg-neutral-700/60 border-neutral-700'}"
							on:click|stopPropagation={() => openFaderEditor(i)}
							title={binding ? `${binding.label} (${faderSummary(binding)})` : `Configure F${i + 1}`}
						>
							<span class="text-[10px] font-mono font-semibold text-neutral-300">F{i + 1}</span>

							<!-- Fader track visual -->
							<div class="relative w-2 h-20 my-1.5 bg-neutral-950 rounded-full border border-neutral-700">
								<div
									class="absolute left-1/2 -translate-x-1/2 w-5 h-3 rounded-xs border {binding
										? 'top-1/3 bg-blue-500/80 border-blue-300'
										: 'bottom-2 bg-neutral-600 border-neutral-500'}"
								></div>
							</div>

							<div class="w-full text-center">
								<div class="text-[10px] font-medium text-neutral-200 truncate">{binding?.label || "—"}</div>
								<div class="text-[9px] text-neutral-400 truncate">{faderSummary(binding)}</div>
							</div>
						</button>
					{/each}
				</div>
			</div>
		</div>

		<!-- Inline Fader Binding Editor -->
		{#if selectedFader !== null}
			<!-- svelte-ignore a11y-click-events-have-key-events a11y-no-static-element-interactions -->
			<div
				class="p-3 bg-neutral-800 border border-blue-500/50 rounded-xl flex flex-col gap-3"
				on:click|stopPropagation
			>
				<div class="flex items-center justify-between">
					<h3 class="text-sm font-semibold text-neutral-200">Configure Fader F{selectedFader + 1}</h3>
					<button
						type="button"
						class="text-xs text-neutral-400 hover:text-neutral-200 cursor-pointer"
						on:click={() => (selectedFader = null)}
					>
						Close
					</button>
				</div>

				<div class="grid grid-cols-1 md:grid-cols-3 gap-3 text-xs">
					<label class="flex flex-col gap-1 text-neutral-300">
						<span>Label</span>
						<input
							type="text"
							bind:value={faderLabel}
							placeholder={`Fader ${selectedFader + 1}`}
							class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
						/>
					</label>

					<label class="flex flex-col gap-1 text-neutral-300">
						<span>Mode</span>
						<select
							bind:value={faderModeType}
							on:change={() => {
								if (faderModeType === "AppVolume") refreshAudioSessions();
							}}
							class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
						>
							<option value="MasterVolume">Master Volume</option>
							<option value="AppVolume">App Volume</option>
							<option value="MicVolume">Mic Volume</option>
							<option value="DialAdapter">Dial Adapter</option>
						</select>
					</label>

					<label class="flex items-center gap-2 text-neutral-300 md:mt-5">
						<input type="checkbox" bind:checked={faderSoftTakeover} class="scale-110" />
						<span>Soft takeover (catch-up before changing)</span>
					</label>
				</div>

				{#if faderModeType === "AppVolume"}
					<div class="flex flex-wrap items-end gap-2 text-xs">
						<label class="flex flex-col gap-1 text-neutral-300 grow min-w-44">
							<span>Process Name (e.g. spotify.exe)</span>
							<input
								type="text"
								bind:value={faderProcessName}
								placeholder="spotify.exe"
								class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
							/>
						</label>

						{#if audioSessions.length > 0}
							<label class="flex flex-col gap-1 text-neutral-300 min-w-44">
								<span>Active Audio Sessions</span>
								<select
									class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
									value=""
									on:change={(e) => {
										const picked = e.currentTarget.value;
										if (picked) faderProcessName = picked;
									}}
								>
									<option value="" disabled>Pick running app…</option>
									{#each audioSessions as session}
										<option value={session}>{session}</option>
									{/each}
								</select>
							</label>
						{/if}

						<button
							type="button"
							class="px-2.5 py-1.5 bg-neutral-700 hover:bg-neutral-600 border border-neutral-600 rounded-lg text-neutral-200 cursor-pointer"
							on:click={refreshAudioSessions}
						>
							Refresh Sessions
						</button>

						{#if audioSessionsUnavailable}
							<span class="text-[11px] text-neutral-400">Session discovery unavailable; enter process name manually.</span>
						{/if}
					</div>
				{:else if faderModeType === "DialAdapter"}
					<div class="grid grid-cols-2 gap-3 text-xs max-w-md">
						<label class="flex flex-col gap-1 text-neutral-300">
							<span>Target Encoder</span>
							<select
								bind:value={faderEncoderPosition}
								class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
							>
								{#each { length: 8 } as _, idx}
									<option value={idx}>E{idx + 1}</option>
								{/each}
							</select>
						</label>
						<label class="flex flex-col gap-1 text-neutral-300">
							<span>Sensitivity</span>
							<input
								type="number"
								min="1"
								max="255"
								step="1"
								bind:value={faderSensitivity}
								class="px-2 py-1.5 bg-neutral-700 border border-neutral-600 rounded-lg text-neutral-200"
							/>
						</label>
					</div>
				{/if}

				{#if faderError}
					<div class="text-xs text-red-400">{faderError}</div>
				{/if}

				<div class="flex items-center justify-end gap-2">
					<button
						type="button"
						disabled={faderSaving}
						class="px-3 py-1 text-xs bg-neutral-700 hover:bg-neutral-600 text-neutral-200 border border-neutral-600 rounded-lg cursor-pointer disabled:opacity-50"
						on:click={clearFaderBinding}
					>
						Clear
					</button>
					<button
						type="button"
						disabled={faderSaving}
						class="px-3 py-1 text-xs bg-blue-600 hover:bg-blue-500 text-white font-medium rounded-lg cursor-pointer disabled:opacity-50"
						on:click={saveFaderBinding}
					>
						Save Binding
					</button>
				</div>
			</div>
		{/if}

		<!-- Middle Section: 8 RGB Pads with Bank A / Bank B Tabs -->
		<div class="flex flex-col p-3 bg-neutral-800/80 border border-neutral-700 rounded-xl gap-3">
			<div class="flex items-center justify-between">
				<span class="text-[11px] uppercase tracking-wider font-medium text-neutral-400">RGB Pads</span>
				<div class="inline-flex rounded-lg bg-neutral-900 p-0.5 border border-neutral-700 text-xs">
					<button
						type="button"
						class="px-3 py-1 rounded-md font-medium transition-colors cursor-pointer {activeBank === 'A'
							? 'bg-neutral-700 text-white'
							: 'text-neutral-400 hover:text-neutral-200'}"
						on:click|stopPropagation={() => (activeBank = "A")}
					>
						Bank A (1–8)
					</button>
					<button
						type="button"
						class="px-3 py-1 rounded-md font-medium transition-colors cursor-pointer {activeBank === 'B'
							? 'bg-neutral-700 text-white'
							: 'text-neutral-400 hover:text-neutral-200'}"
						on:click|stopPropagation={() => (activeBank = "B")}
					>
						Bank B (9–16)
					</button>
				</div>
			</div>

			<div class="grid grid-cols-4 sm:grid-cols-8 gap-2 place-items-center">
				{#each { length: 8 } as _, i (bankOffset + i)}
					{@const pos = bankOffset + i}
					{@const led = padLedColour(profile.keys, pos)}
					<div class="flex flex-col items-center gap-1">
						<div
							class="w-[84px] h-[84px] flex items-center justify-center rounded-2xl transition-shadow"
							style={led ? `box-shadow: 0 0 0 2px ${led}, 0 0 10px ${led}55;` : ""}
						>
							<Key
								context={{ device: device.id, profile: profile.id, controller: "Keypad", position: pos }}
								bind:inslot={profile.keys[pos]}
								on:dragover={handleDragOver}
								on:drop={(event) => handleDrop(event, "Keypad", pos)}
								on:dragstart={(event) => handleDragStart(event, "Keypad", pos)}
								{handlePaste}
								scale={0.68}
								label={`Pad ${activeBank}${i + 1}`}
							/>
						</div>
						<span class="text-[10px] font-mono text-neutral-400">P{i + 1}</span>
					</div>
				{/each}
			</div>
		</div>

		<!-- Bottom Section: 25-Key Non-Pageable Mini-Keyboard Strip (C3–C5) -->
		<div class="flex flex-col p-3 bg-neutral-800/80 border border-neutral-700 rounded-xl gap-2.5">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div class="flex items-center gap-3">
					<span class="text-[11px] uppercase tracking-wider font-medium text-neutral-400">25-Key Mini Keyboard (C3–C5)</span>
					<div class="flex items-center gap-2 text-[10px] text-neutral-400">
						<span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-emerald-400"></span>Global</span>
						<span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-blue-400"></span>Profile Override</span>
					</div>
				</div>

				<div class="inline-flex rounded-lg bg-neutral-900 p-0.5 border border-neutral-700 text-xs">
					<button
						type="button"
						class="px-2.5 py-1 rounded-md font-medium transition-colors cursor-pointer {pianoEditMode === 'override'
							? 'bg-blue-600/80 text-white'
							: 'text-neutral-400 hover:text-neutral-200'}"
						on:click|stopPropagation={() => (pianoEditMode = "override")}
					>
						Profile Override
					</button>
					<button
						type="button"
						class="px-2.5 py-1 rounded-md font-medium transition-colors cursor-pointer {pianoEditMode === 'global'
							? 'bg-emerald-600/80 text-white'
							: 'text-neutral-400 hover:text-neutral-200'}"
						on:click|stopPropagation={() => {
							pianoEditMode = "global";
							if (globalPianoUnavailable) loadGlobalPianoKeys();
						}}
					>
						Global Defaults
					</button>
				</div>
			</div>

			<!-- Keyboard Visual -->
			<div class="relative w-full h-24 bg-neutral-950 rounded-lg border border-neutral-700 overflow-hidden">
				<!-- 15 White Keys -->
				<div class="flex w-full h-full">
					{#each WHITE_KEYS as key}
						{@const eff = effectivePianoSlot(profile.piano_keys, globalPianoKeys, key.index)}
						{@const isSelected = selectedPianoKey === key.index}
						<button
							type="button"
							class="relative flex-1 h-full flex flex-col justify-end items-center pb-1.5 border-r border-neutral-400/60 last:border-r-0 transition-colors cursor-pointer {isSelected
								? 'bg-sky-100'
								: 'bg-neutral-200 hover:bg-white'}"
							title={`${key.name}${eff.instance ? `: ${eff.instance.action.name} (${eff.source})` : " (unbound)"}`}
							on:click|stopPropagation={() => selectPianoKey(key.index)}
							on:dragover={handleDragOver}
							on:drop={(event) => handlePianoDrop(event, key.index)}
							on:contextmenu|preventDefault|stopPropagation={() => clearPianoKey(key.index)}
						>
							{#if eff.source === "override"}
								<span class="w-2 h-2 rounded-full bg-blue-500 mb-1" title="Profile Override"></span>
							{:else if eff.source === "global"}
								<span class="w-2 h-2 rounded-full bg-emerald-500 mb-1" title="Global Default"></span>
							{/if}
							<span class="text-[9px] font-mono font-semibold text-neutral-700 leading-none">{key.name}</span>
						</button>
					{/each}
				</div>

				<!-- 10 Black Keys Overlaid -->
				{#each BLACK_KEYS as key}
					{@const eff = effectivePianoSlot(profile.piano_keys, globalPianoKeys, key.index)}
					{@const isSelected = selectedPianoKey === key.index}
					{@const leftPct = ((key.whiteIndex + 1) / WHITE_KEYS.length) * 100}
					<button
						type="button"
						class="absolute top-0 -translate-x-1/2 w-[4.4%] h-[60%] z-10 flex flex-col justify-end items-center pb-1 rounded-b-md border transition-colors cursor-pointer {isSelected
							? 'bg-neutral-700 border-blue-400'
							: 'bg-neutral-900 hover:bg-neutral-800 border-neutral-700'}"
						style={`left: ${leftPct}%;`}
						title={`${key.name}${eff.instance ? `: ${eff.instance.action.name} (${eff.source})` : " (unbound)"}`}
						on:click|stopPropagation={() => selectPianoKey(key.index)}
						on:dragover={handleDragOver}
						on:drop={(event) => handlePianoDrop(event, key.index)}
						on:contextmenu|preventDefault|stopPropagation={() => clearPianoKey(key.index)}
					>
						{#if eff.source === "override"}
							<span class="w-1.5 h-1.5 rounded-full bg-blue-400 mb-0.5" title="Profile Override"></span>
						{:else if eff.source === "global"}
							<span class="w-1.5 h-1.5 rounded-full bg-emerald-400 mb-0.5" title="Global Default"></span>
						{/if}
						<span class="text-[8px] font-mono text-neutral-400 leading-none">{key.name.replace(/\d/, "")}</span>
					</button>
				{/each}
			</div>

			<!-- Selected Key Status Strip -->
			<div class="flex flex-wrap items-center justify-between gap-2 text-xs text-neutral-400 min-h-6">
				{#if selectedPianoDef && selectedPianoEffective}
					<div class="flex items-center gap-2">
						<span class="font-mono font-semibold text-neutral-200">{selectedPianoDef.name}</span>
						{#if selectedPianoEffective.instance}
							<span class="text-neutral-300">{selectedPianoEffective.instance.action.name}</span>
							<span
								class="px-1.5 py-0.5 text-[10px] rounded font-medium {selectedPianoEffective.source === 'override'
									? 'bg-blue-500/20 text-blue-300'
									: 'bg-emerald-500/20 text-emerald-300'}"
							>
								{selectedPianoEffective.source === "override" ? "Override" : "Global"}
							</span>
						{:else}
							<span>Unbound — drag an action onto this key</span>
						{/if}
					</div>
					{#if (pianoEditMode === "override" && profile.piano_keys?.[selectedPianoDef.index]) || (pianoEditMode === "global" && globalPianoKeys[selectedPianoDef.index])}
						<button
							type="button"
							class="px-2 py-0.5 text-xs bg-neutral-700 hover:bg-red-600/70 text-neutral-200 rounded border border-neutral-600 cursor-pointer"
							on:click|stopPropagation={() => clearPianoKey(selectedPianoDef.index)}
						>
							Clear {pianoEditMode === "override" ? "Override" : "Global"}
						</button>
					{/if}
				{:else}
					<span>Drag any action onto a piano key to bind ({pianoEditMode === "override" ? "Profile Override" : "Global Default"}). Right-click a key to clear.</span>
				{/if}

				{#if pianoError}
					<span class="text-red-400">{pianoError}</span>
				{/if}
			</div>
		</div>
	</div>
</div>

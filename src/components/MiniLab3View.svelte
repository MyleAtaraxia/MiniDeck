<script lang="ts">
	import type { Action } from "$lib/Action";
	import type { ActionInstance } from "$lib/ActionInstance";
	import type { Context } from "$lib/Context";
	import type { DeviceInfo } from "$lib/DeviceInfo";
	import type { Profile } from "$lib/Profile";
	import type { CopiedItem } from "$lib/propertyInspector";

	import Key from "./Key.svelte";

	import { inspectedInstance, inspectedParentAction } from "$lib/propertyInspector";
	import { settings } from "$lib/settings";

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

	type FaderUpdateEvent = {
		index: number;
		percent: number;
		cue: string | null;
	};

	type UpdateStateEvent = { context: string; contents: ActionInstance | null };
	type InstanceRequest = () => Promise<ActionInstance | null>;

	let status: MiniLab3Status = { state: "Disconnected" };
	let pausePending = false;

	let oled: OledUpdateEvent = { line1: "MiniDeck", line2: profile.id, progress: null };
	let activeBank: "A" | "B" = "A";
	let faderLevels: number[] = [0, 0, 0, 0];
	let activeFaderDrag: number | null = null;
	let dragTarget: string | null = null;

	function extractSlotPercent(slot: ActionInstance | null | undefined): number | null {
		if (!slot) return null;
		const state = slot.states?.[slot.current_state];
		const text = state?.text ?? "";
		const match = text.match(/(\d{1,3})%/);
		if (!match) return null;
		const parsed = parseInt(match[1], 10);
		return Number.isFinite(parsed) ? Math.max(0, Math.min(100, parsed)) : null;
	}

	function syncFadersFromProfile(sliders: (ActionInstance | null)[] | undefined) {
		if (!sliders) return;
		let changed = false;
		for (let i = 0; i < 4; i++) {
			if (activeFaderDrag === i) continue;
			const pct = extractSlotPercent(sliders[8 + i]);
			if (pct !== null && faderLevels[i] !== pct) {
				faderLevels[i] = pct;
				changed = true;
			}
		}
		if (changed) faderLevels = faderLevels;
	}

	$: syncFadersFromProfile(profile?.sliders);

	function updateFaderFromPointer(index: number, track: HTMLElement, clientY: number) {
		const rect = track.getBoundingClientRect();
		if (rect.height <= 0) return;
		const ratio = 1 - (clientY - rect.top) / rect.height;
		const pct = Math.max(0, Math.min(100, Math.round(ratio * 100)));
		if (faderLevels[index] !== pct) {
			faderLevels[index] = pct;
			faderLevels = faderLevels;
			invoke("set_fader_value", { device: device.id, position: index, percent: pct }).catch(() => {});
		}
	}

	function handleFaderPointerDown(index: number, event: PointerEvent) {
		event.stopPropagation();
		const track = event.currentTarget as HTMLElement;
		track.setPointerCapture(event.pointerId);
		activeFaderDrag = index;
		updateFaderFromPointer(index, track, event.clientY);
	}

	function handleFaderPointerMove(index: number, event: PointerEvent) {
		if (activeFaderDrag !== index) return;
		event.stopPropagation();
		updateFaderFromPointer(index, event.currentTarget as HTMLElement, event.clientY);
	}

	function handleFaderPointerUp(index: number, event: PointerEvent) {
		if (activeFaderDrag !== index) return;
		event.stopPropagation();
		const track = event.currentTarget as HTMLElement;
		if (track.hasPointerCapture(event.pointerId)) {
			track.releasePointerCapture(event.pointerId);
		}
		activeFaderDrag = null;
	}

	let padThresholdDraft = 1;
	let padThresholdSynced: number | null = null;
	$: if ($settings?.pad_velocity_threshold != null && $settings.pad_velocity_threshold !== padThresholdSynced) {
		padThresholdSynced = $settings.pad_velocity_threshold;
		padThresholdDraft = $settings.pad_velocity_threshold;
	}

	function handlePadForceInput(event: Event) {
		const value = Math.max(1, Math.min(127, Math.round(Number((event.currentTarget as HTMLInputElement).value))));
		padThresholdDraft = value;
		invoke("set_pad_velocity_threshold", { threshold: value }).catch(() => {});
	}

	function handlePadForceChange(event: Event) {
		const value = Math.max(1, Math.min(127, Math.round(Number((event.currentTarget as HTMLInputElement).value))));
		padThresholdDraft = value;
		if ($settings && $settings.pad_velocity_threshold !== value) {
			padThresholdSynced = value;
			settings.set({ ...$settings, pad_velocity_threshold: value });
		}
	}

	// Piano strip state
	let pianoEditMode: "override" | "global" = "override";
	let globalPianoKeys: (ActionInstance | null)[] = Array(25).fill(null);
	let globalPianoUnavailable = false;
	let selectedPianoKey: number | null = null;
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
		if (destroyed) fn();
		else unlisteners.push(fn);
	}

	onMount(async () => {
		try {
			const nextStatus = await invoke<MiniLab3Status>("get_minilab3_status");
			if (!destroyed) status = nextStatus;
		} catch {}

		if (!destroyed) {
			await loadGlobalPianoKeys();
		}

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
		registerUnlisten(
			await listen<FaderUpdateEvent>("minilab3_fader_update", ({ payload }) => {
				if (payload.index >= 0 && payload.index < 4) {
					faderLevels[payload.index] = payload.percent;
					faderLevels = faderLevels;
				}
			}),
		);
		registerUnlisten(
			await listen<UpdateStateEvent>("update_state", ({ payload }) => {
				const parts = payload.context.split(".");
				if (parts[0] !== device.id || parts[1] !== profile.id || parts[2] !== "Encoder") return;
				const pos = parseInt(parts[3], 10);
				if (pos >= 8 && pos < 12) {
					const idx = pos - 8;
					if (activeFaderDrag === idx) return;
					const pct = extractSlotPercent(payload.contents);
					if (pct !== null && faderLevels[idx] !== pct) {
						faderLevels[idx] = pct;
						faderLevels = faderLevels;
					}
				}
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
		if (controller === "Encoder") {
			while (profile.sliders.length < 12) profile.sliders.push(null);
			return profile.sliders;
		}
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

	function handleDragOver(event: DragEvent, targetKey?: string) {
		event.preventDefault();
		event.stopPropagation();
		if (targetKey) dragTarget = targetKey;
		if (!event.dataTransfer) return;
		if (event.dataTransfer.types.includes("action")) event.dataTransfer.dropEffect = "copy";
		else if (event.dataTransfer.types.includes("controller")) event.dataTransfer.dropEffect = "move";
	}

	function handleDragLeave(event: DragEvent, targetKey: string) {
		const current = event.currentTarget as HTMLElement | null;
		const related = event.relatedTarget as Node | null;
		if (current && related && current.contains(related)) return;
		if (dragTarget === targetKey) dragTarget = null;
	}

	async function removeSlot(controller: string, position: number) {
		const array = slotArrayFor(controller);
		const existing = array[position];
		if (!existing) return;
		try {
			await invoke("remove_instance", { context: existing.context });
			array[position] = null;
			profile = profile;
			if ($inspectedInstance === existing.context) {
				$inspectedInstance = null;
			}
		} catch (error) {
			showDropNotice(`Failed to remove action: ${error}`);
		}
	}

	async function handleWindowKeydown(event: KeyboardEvent) {
		if (event.defaultPrevented || selectedDevice !== device.id || $inspectedParentAction) return;
		if (event.key !== "Delete" && event.key !== "Backspace") return;
		const target = event.target as HTMLElement | null;
		if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable)) {
			return;
		}
		if (typeof $inspectedInstance === "string") {
			const parts = $inspectedInstance.split(".");
			if (parts.length >= 4 && parts[0] === device.id) {
				const prof = parts[1];
				const ctrl = parts[2];
				const pos = parseInt(parts[3], 10);
				if (Number.isNaN(pos)) return;
				if (prof === "__global_piano") {
					event.preventDefault();
					pianoEditMode = "global";
					await clearPianoKey(pos);
					return;
				}
				if (prof === profile.id && (ctrl === "Keypad" || ctrl === "Encoder" || ctrl === "PianoKey")) {
					event.preventDefault();
					await removeSlot(ctrl, pos);
				}
			}
		}
	}

	async function handleDrop(event: DragEvent, controller: string, position: number) {
		event.preventDefault();
		event.stopPropagation();
		dragTarget = null;
		const { dataTransfer } = event;
		const context: Context = { device: device.id, profile: profile.id, controller, position };
		const array = slotArrayFor(controller);
		try {
			if (dataTransfer?.getData("action")) {
				const action: Action = JSON.parse(dataTransfer.getData("action"));
				const required = controller === "PianoKey" ? "Keypad" : controller;
				if (!action.controllers.includes(required)) {
					showDropNotice(
						controller === "Encoder"
							? `"${action.name}" does not support dials or faders.`
							: `"${action.name}" is not compatible with this control.`,
					);
					return;
				}
				if (array[position]) {
					await invoke("remove_instance", { context: array[position]!.context });
					array[position] = null;
				}
				const create: InstanceRequest = () => invoke("create_instance", { context, action });
				const created = await withLatestState(context, create);
				if (!created) {
					showDropNotice(`Could not bind "${action.name}" to this slot.`);
					return;
				}
				array[position] = created;
				profile = profile;
				$inspectedInstance = created.context;
			} else if (dataTransfer?.getData("controller")) {
				const oldController = dataTransfer.getData("controller");
				const oldArray = slotArrayFor(oldController);
				const oldPosition = parseInt(dataTransfer.getData("position"), 10);
				if (oldController === controller && oldPosition === position) return;
				if (oldController !== controller) {
					showDropNotice("Actions can only be moved between the same control type.");
					return;
				}
				if (array[position]) {
					showDropNotice("Destination slot is occupied — clear it first or drop an action from the list to replace it.");
					return;
				}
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
		} catch (error) {
			showDropNotice(`Drop failed: ${error}`);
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
		const override = profile.piano_keys?.[index] ?? null;
		const globalSlot = globalPianoKeys[index] ?? null;
		if (pianoEditMode === "override") {
			if (override) $inspectedInstance = override.context;
			else if (globalSlot) $inspectedInstance = globalSlot.context;
			else $inspectedInstance = { device: device.id, profile: profile.id, controller: "PianoKey", position: index };
		} else {
			$inspectedInstance = globalSlot ? globalSlot.context : null;
		}
	}

	async function handlePianoDrop(event: DragEvent, index: number) {
		event.preventDefault();
		event.stopPropagation();
		dragTarget = null;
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
			showDropNotice(`Failed to bind piano key: ${error}`);
		}
	}

	async function clearPianoKey(index: number) {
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
			showDropNotice(`Failed to clear piano key: ${error}`);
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

<svelte:window on:dragend={() => (dragTarget = null)} on:keydown={handleWindowKeydown} />

<!-- svelte-ignore a11y-click-events-have-key-events a11y-no-static-element-interactions -->
<div
	class="flex flex-col grow items-center px-6 py-3 overflow-auto gap-5 select-none"
	class:hidden={$inspectedParentAction || selectedDevice != device.id}
	on:click={() => inspectedInstance.set(null)}
>
	{#if dropNotice}
		<div class="px-3 py-1.5 text-xs text-amber-200 bg-amber-900/50 border border-amber-500/40 rounded-lg max-w-4xl w-full">
			{dropNotice}
		</div>
	{/if}

	<!-- Compact Utility Bar -->
	<div class="flex flex-wrap items-center justify-between gap-3 max-w-4xl w-full">
		<div class="flex items-center gap-2.5">
			{#if status.state === "Connected"}
				<span class="inline-flex items-center gap-1.5 text-xs text-emerald-300">
					<span class="w-2 h-2 rounded-full bg-emerald-400"></span>
					Connected
				</span>
			{:else if status.state === "Paused"}
				<span class="inline-flex items-center gap-1.5 text-xs text-amber-300">
					<span class="w-2 h-2 rounded-full bg-amber-400"></span>
					Paused
				</span>
			{:else if status.state === "Busy"}
				<span class="inline-flex items-center gap-1.5 text-xs text-orange-300" title={status.reason}>
					<span class="w-2 h-2 rounded-full bg-orange-400"></span>
					Busy
				</span>
			{:else}
				<span class="inline-flex items-center gap-1.5 text-xs text-neutral-400">
					<span class="w-2 h-2 rounded-full bg-neutral-500"></span>
					Disconnected
				</span>
			{/if}

			<div class="inline-flex rounded-lg bg-neutral-900 p-0.5 border border-neutral-700 text-xs">
				<button
					type="button"
					class="px-2.5 py-0.5 rounded-md font-medium transition-colors cursor-pointer {activeBank === 'A'
						? 'bg-neutral-700 text-white'
						: 'text-neutral-400 hover:text-neutral-200'}"
					on:click|stopPropagation={() => (activeBank = "A")}
				>
					Bank A
				</button>
				<button
					type="button"
					class="px-2.5 py-0.5 rounded-md font-medium transition-colors cursor-pointer {activeBank === 'B'
						? 'bg-neutral-700 text-white'
						: 'text-neutral-400 hover:text-neutral-200'}"
					on:click|stopPropagation={() => (activeBank = "B")}
				>
					Bank B
				</button>
			</div>
		</div>

		<div class="flex items-center gap-1.5">
			<div class="flex items-center gap-2 px-2.5 py-1 bg-neutral-950 border border-neutral-800 rounded-md font-mono text-[11px] text-sky-100">
				<span class="font-semibold truncate max-w-[130px]">{oled.line1 || "MiniDeck"}</span>
				<span class="text-neutral-600">·</span>
				<span class="text-sky-300/90 truncate max-w-[130px]">{oled.line2 || profile.id}</span>
				{#if oledProgressPct !== null}
					<div class="w-12 h-1.5 bg-neutral-800 rounded-xs overflow-hidden shrink-0">
						<div class="h-full bg-sky-300" style={`width: ${oledProgressPct}%;`}></div>
					</div>
				{/if}
			</div>

			{#if $settings}
				<select
					aria-label="OLED idle display mode"
					title="OLED idle screen mode"
					value={$settings.oled_idle_mode ?? "cycle"}
					on:change={(e) => {
						if ($settings) $settings.oled_idle_mode = e.currentTarget.value;
					}}
					on:click|stopPropagation
					on:pointerdown|stopPropagation
					class="px-1.5 py-1 text-[11px] rounded-md bg-neutral-900 border border-neutral-700 text-neutral-300 hover:text-white cursor-pointer"
				>
					<option value="cycle">Cycle</option>
					<option value="clock">Clock</option>
					<option value="stats">Stats</option>
					<option value="media">Media</option>
					<option value="profile">Profile</option>
				</select>
			{/if}
		</div>

		<div class="flex items-center gap-3">
			<!-- svelte-ignore a11y-click-events-have-key-events a11y-no-static-element-interactions -->
			<div
				class="flex items-center gap-2 text-xs text-neutral-300"
				title="Minimum pad hit force (1 = lightest tap, 127 = hardest press)"
				on:click|stopPropagation
				on:pointerdown|stopPropagation
			>
				<span class="text-neutral-400">Pad Force</span>
				<input
					type="range"
					min="1"
					max="127"
					value={padThresholdDraft}
					on:input={handlePadForceInput}
					on:change={handlePadForceChange}
					class="w-24 accent-blue-500 cursor-pointer"
				/>
				<span class="w-6 text-right font-mono text-[11px] tabular-nums text-neutral-300">{padThresholdDraft}</span>
			</div>

			<button
				type="button"
				class="px-2.5 py-1 text-xs rounded-lg border transition-colors cursor-pointer disabled:opacity-50 {status.state === 'Paused'
					? 'bg-emerald-600/20 hover:bg-emerald-600/30 text-emerald-200 border-emerald-500/40'
					: 'bg-neutral-800 hover:bg-neutral-700 text-neutral-300 border-neutral-700'}"
				disabled={pausePending}
				on:click|stopPropagation={togglePause}
			>
				{status.state === "Paused" ? "Resume MIDI" : "Pause MIDI"}
			</button>
		</div>
	</div>

	<!-- Row 1: 8 RGB Pads -->
	<div class="flex flex-col items-center gap-1.5">
		<div class="flex flex-row items-center gap-1">
			{#each { length: 8 } as _, i (bankOffset + i)}
				{@const pos = bankOffset + i}
				{@const led = padLedColour(profile.keys, pos)}
				{@const padKey = `Keypad:${pos}`}
				<div class="flex flex-col items-center gap-0.5">
					<!-- svelte-ignore a11y-no-static-element-interactions -->
					<div
						class="group relative w-[104px] h-[104px] flex items-center justify-center rounded-2xl transition-all {dragTarget === padKey
							? 'ring-2 ring-blue-400 bg-blue-500/20'
							: ''}"
						style={led ? `box-shadow: 0 0 0 2px ${led}, 0 0 10px ${led}55;` : ""}
						on:dragover={(event) => handleDragOver(event, padKey)}
						on:dragleave={(event) => handleDragLeave(event, padKey)}
						on:drop={(event) => handleDrop(event, "Keypad", pos)}
					>
						<Key
							context={{ device: device.id, profile: profile.id, controller: "Keypad", position: pos }}
							bind:inslot={profile.keys[pos]}
							on:dragstart={(event) => handleDragStart(event, "Keypad", pos)}
							{handlePaste}
							scale={0.82}
							label={`Pad ${activeBank}${i + 1}`}
						/>
						{#if profile.keys[pos]}
							<button
								type="button"
								title="Remove action"
								class="absolute top-0 right-0 w-5 h-5 rounded-full bg-neutral-900/90 hover:bg-red-600 text-neutral-300 hover:text-white border border-neutral-600 text-xs leading-none flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity cursor-pointer z-20"
								on:click|stopPropagation={() => removeSlot("Keypad", pos)}
							>
								×
							</button>
						{/if}
					</div>
					<span class="text-[10px] font-mono text-neutral-500">P{i + 1}</span>
				</div>
			{/each}
		</div>
	</div>

	<!-- Row 2: 8 Dials / Encoders (E1–E8) -->
	<div class="flex flex-col items-center gap-1.5">
		<div class="flex flex-row items-center gap-1">
			{#each { length: 8 } as _, i}
				{@const encKey = `Encoder:${i}`}
				<div class="flex flex-col items-center gap-0.5">
					<!-- svelte-ignore a11y-no-static-element-interactions -->
					<div
						class="group relative w-[104px] h-[104px] flex items-center justify-center rounded-full transition-all {dragTarget === encKey
							? 'ring-2 ring-blue-400 bg-blue-500/20'
							: ''}"
						on:dragover={(event) => handleDragOver(event, encKey)}
						on:dragleave={(event) => handleDragLeave(event, encKey)}
						on:drop={(event) => handleDrop(event, "Encoder", i)}
					>
						<Key
							context={{ device: device.id, profile: profile.id, controller: "Encoder", position: i }}
							bind:inslot={profile.sliders[i]}
							on:dragstart={(event) => handleDragStart(event, "Encoder", i)}
							{handlePaste}
							scale={0.82}
							label={`Encoder E${i + 1}`}
						/>
						{#if profile.sliders[i]}
							<button
								type="button"
								title="Remove action"
								class="absolute top-0 right-0 w-5 h-5 rounded-full bg-neutral-900/90 hover:bg-red-600 text-neutral-300 hover:text-white border border-neutral-600 text-xs leading-none flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity cursor-pointer z-20"
								on:click|stopPropagation={() => removeSlot("Encoder", i)}
							>
								×
							</button>
						{/if}
					</div>
					<span class="text-[10px] font-mono text-neutral-500">E{i + 1}</span>
				</div>
			{/each}
		</div>
	</div>

	<!-- Row 3: 4 Vertical Faders (F1–F4, native Stream Deck+ Encoder slots 8–11) -->
	<div class="flex flex-col items-center gap-1.5">
		<div class="flex flex-row items-end gap-8">
			{#each { length: 4 } as _, i}
				{@const pos = 8 + i}
				{@const faderKey = `Encoder:${pos}`}
				{@const pct = faderLevels[i]}
				<!-- svelte-ignore a11y-no-static-element-interactions -->
				<div
					class="flex flex-col items-center gap-2 px-3 py-2.5 rounded-xl border transition-colors {dragTarget === faderKey
						? 'border-blue-400 bg-blue-500/15'
						: 'border-neutral-800 bg-neutral-900/50'}"
					on:dragover={(event) => handleDragOver(event, faderKey)}
					on:dragleave={(event) => handleDragLeave(event, faderKey)}
					on:drop={(event) => handleDrop(event, "Encoder", pos)}
				>
					<!-- Bound Action Slot (accepts OBS, WaveLink, or any Encoder plugin) -->
					<div class="group relative w-[74px] h-[74px] flex items-center justify-center">
						<Key
							context={{ device: device.id, profile: profile.id, controller: "Encoder", position: pos }}
							bind:inslot={profile.sliders[pos]}
							on:dragstart={(event) => handleDragStart(event, "Encoder", pos)}
							{handlePaste}
							isFader
							scale={0.6}
							label={`Fader F${i + 1}`}
						/>
						{#if profile.sliders[pos]}
							<button
								type="button"
								title="Remove action"
								class="absolute -top-1 -right-1 w-5 h-5 rounded-full bg-neutral-900/90 hover:bg-red-600 text-neutral-300 hover:text-white border border-neutral-600 text-xs leading-none flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity cursor-pointer z-20"
								on:click|stopPropagation={() => removeSlot("Encoder", pos)}
							>
								×
							</button>
						{/if}
					</div>

					<!-- Physical Vertical Fader Track -->
					<div
						role="slider"
						tabindex="0"
						aria-label={`Fader F${i + 1}`}
						aria-valuemin="0"
						aria-valuemax="100"
						aria-valuenow={pct}
						class="relative w-10 h-28 flex items-center justify-center cursor-ns-resize touch-none"
						on:click|stopPropagation
						on:pointerdown={(event) => handleFaderPointerDown(i, event)}
						on:pointermove={(event) => handleFaderPointerMove(i, event)}
						on:pointerup={(event) => handleFaderPointerUp(i, event)}
						on:pointercancel={(event) => handleFaderPointerUp(i, event)}
					>
						<!-- Scale ticks -->
						<div class="absolute inset-y-2 left-0.5 flex flex-col justify-between pointer-events-none">
							<span class="w-1.5 h-px bg-neutral-600"></span>
							<span class="w-1 h-px bg-neutral-700"></span>
							<span class="w-1.5 h-px bg-neutral-600"></span>
							<span class="w-1 h-px bg-neutral-700"></span>
							<span class="w-1.5 h-px bg-neutral-600"></span>
						</div>
						<div class="absolute inset-y-2 right-0.5 flex flex-col justify-between pointer-events-none">
							<span class="w-1.5 h-px bg-neutral-600"></span>
							<span class="w-1 h-px bg-neutral-700"></span>
							<span class="w-1.5 h-px bg-neutral-600"></span>
							<span class="w-1 h-px bg-neutral-700"></span>
							<span class="w-1.5 h-px bg-neutral-600"></span>
						</div>

						<!-- Recessed fader groove + live level fill -->
						<div class="relative w-2 h-full bg-neutral-950 rounded-full border border-neutral-700 overflow-hidden pointer-events-none">
							<div
								class="absolute bottom-0 inset-x-0 bg-sky-500/80 transition-[height] duration-75"
								style={`height: ${pct}%;`}
							></div>
						</div>

						<!-- Tactile fader cap -->
						<div
							class="absolute left-1/2 -translate-x-1/2 translate-y-1/2 w-8 h-4 rounded-sm bg-neutral-200 border border-neutral-400 shadow-md flex items-center justify-center pointer-events-none"
							style={`bottom: ${pct}%;`}
						>
							<div class="w-5 h-0.5 rounded-full bg-neutral-700"></div>
						</div>
					</div>

					<div class="flex items-center gap-1.5 text-[10px] font-mono">
						<span class="text-neutral-300 font-semibold">F{i + 1}</span>
						<span class="text-neutral-500 tabular-nums">{pct}%</span>
					</div>
				</div>
			{/each}
		</div>
	</div>

	<!-- Row 4: 25-Key Mini Keyboard (C3–C5) -->
	<div class="flex flex-col gap-2 max-w-4xl w-full pt-1">
		<div class="flex items-center justify-between text-xs">
			<div class="flex items-center gap-2 text-neutral-400">
				{#if selectedPianoDef && selectedPianoEffective}
					<span class="font-mono font-semibold text-neutral-200">{selectedPianoDef.name}</span>
					{#if selectedPianoEffective.instance}
						<span class="text-neutral-300">{selectedPianoEffective.instance.action.name}</span>
						{#if (pianoEditMode === "override" && profile.piano_keys?.[selectedPianoDef.index]) || (pianoEditMode === "global" && globalPianoKeys[selectedPianoDef.index])}
							<button
								type="button"
								class="px-2 py-0.5 text-[11px] bg-neutral-800 hover:bg-red-600/80 text-neutral-200 rounded border border-neutral-700 cursor-pointer"
								on:click|stopPropagation={() => clearPianoKey(selectedPianoDef.index)}
							>
								Clear
							</button>
						{/if}
					{:else}
						<span>Unbound</span>
					{/if}
				{:else}
					<span class="text-[11px] text-neutral-500">Keys C3–C5</span>
				{/if}
			</div>

			<div class="inline-flex rounded-lg bg-neutral-900 p-0.5 border border-neutral-700 text-[11px]">
				<button
					type="button"
					class="px-2 py-0.5 rounded-md font-medium transition-colors cursor-pointer {pianoEditMode === 'override'
						? 'bg-blue-600/80 text-white'
						: 'text-neutral-400 hover:text-neutral-200'}"
					on:click|stopPropagation={() => (pianoEditMode = "override")}
				>
					Profile
				</button>
				<button
					type="button"
					class="px-2 py-0.5 rounded-md font-medium transition-colors cursor-pointer {pianoEditMode === 'global'
						? 'bg-emerald-600/80 text-white'
						: 'text-neutral-400 hover:text-neutral-200'}"
					on:click|stopPropagation={() => {
						pianoEditMode = "global";
						if (globalPianoUnavailable) loadGlobalPianoKeys();
					}}
				>
					Global
				</button>
			</div>
		</div>

		<div class="relative w-full h-20 bg-neutral-950 rounded-lg border border-neutral-700 overflow-hidden">
			<div class="flex w-full h-full">
				{#each WHITE_KEYS as key}
					{@const eff = effectivePianoSlot(profile.piano_keys, globalPianoKeys, key.index)}
					{@const isSelected = selectedPianoKey === key.index}
					{@const pianoKeyId = `Piano:${key.index}`}
					<!-- svelte-ignore a11y-click-events-have-key-events -->
					<div
						role="button"
						tabindex="0"
						class="relative flex-1 h-full flex flex-col justify-end items-center pb-1 border-r border-neutral-400/60 last:border-r-0 transition-colors cursor-pointer {dragTarget === pianoKeyId
							? 'bg-blue-300 ring-2 ring-inset ring-blue-500'
							: isSelected
								? 'bg-sky-100'
								: 'bg-neutral-200 hover:bg-white'}"
						title={`${key.name}${eff.instance ? `: ${eff.instance.action.name} (${eff.source})` : ""}`}
						on:click|stopPropagation={() => selectPianoKey(key.index)}
						on:dragover={(event) => handleDragOver(event, pianoKeyId)}
						on:dragleave={(event) => handleDragLeave(event, pianoKeyId)}
						on:drop={(event) => handlePianoDrop(event, key.index)}
						on:contextmenu|preventDefault|stopPropagation={() => clearPianoKey(key.index)}
					>
						{#if eff.source === "override"}
							<span class="w-1.5 h-1.5 rounded-full bg-blue-500 mb-0.5"></span>
						{:else if eff.source === "global"}
							<span class="w-1.5 h-1.5 rounded-full bg-emerald-500 mb-0.5"></span>
						{/if}
						<span class="text-[9px] font-mono font-semibold text-neutral-700 leading-none pointer-events-none">{key.name}</span>
					</div>
				{/each}
			</div>

			{#each BLACK_KEYS as key}
				{@const eff = effectivePianoSlot(profile.piano_keys, globalPianoKeys, key.index)}
				{@const isSelected = selectedPianoKey === key.index}
				{@const pianoKeyId = `Piano:${key.index}`}
				{@const leftPct = ((key.whiteIndex + 1) / WHITE_KEYS.length) * 100}
				<!-- svelte-ignore a11y-click-events-have-key-events -->
				<div
					role="button"
					tabindex="0"
					class="absolute top-0 -translate-x-1/2 w-[4.4%] h-[58%] z-10 flex flex-col justify-end items-center pb-0.5 rounded-b-md border transition-colors cursor-pointer {dragTarget === pianoKeyId
						? 'bg-blue-600 border-blue-300'
						: isSelected
							? 'bg-neutral-700 border-blue-400'
							: 'bg-neutral-900 hover:bg-neutral-800 border-neutral-700'}"
					style={`left: ${leftPct}%;`}
					title={`${key.name}${eff.instance ? `: ${eff.instance.action.name} (${eff.source})` : ""}`}
					on:click|stopPropagation={() => selectPianoKey(key.index)}
					on:dragover={(event) => handleDragOver(event, pianoKeyId)}
					on:dragleave={(event) => handleDragLeave(event, pianoKeyId)}
					on:drop={(event) => handlePianoDrop(event, key.index)}
					on:contextmenu|preventDefault|stopPropagation={() => clearPianoKey(key.index)}
				>
					{#if eff.source === "override"}
						<span class="w-1.5 h-1.5 rounded-full bg-blue-400 mb-0.5 pointer-events-none"></span>
					{:else if eff.source === "global"}
						<span class="w-1.5 h-1.5 rounded-full bg-emerald-400 mb-0.5 pointer-events-none"></span>
					{/if}
					<span class="text-[8px] font-mono text-neutral-400 leading-none pointer-events-none">{key.name.replace(/\d/, "")}</span>
				</div>
			{/each}
		</div>
	</div>
</div>

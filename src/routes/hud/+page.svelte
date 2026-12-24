<script lang="ts">
	import type { ActionInstance } from "$lib/ActionInstance";
	import type { Profile } from "$lib/Profile";

	import { initPortBase } from "$lib/ports";
	import { renderImage } from "$lib/rendererHelper";

	import { invoke } from "@tauri-apps/api/core";
	import { listen, type UnlistenFn } from "@tauri-apps/api/event";
	import { onDestroy, onMount, tick } from "svelte";

	const HUD_TIMEOUT_MS = 2200;

	let deviceId = "ml3-minilab3";
	let profileName = "Default";
	let activeBank: "A" | "B" = "A";
	let pads: (ActionInstance | null)[] = Array(8).fill(null);
	let canvases: (HTMLCanvasElement | null)[] = Array(8).fill(null);
	let visible = false;

	let hideTimer: ReturnType<typeof setTimeout> | null = null;
	let fadeTimer: ReturnType<typeof setTimeout> | null = null;
	let seq = 0;
	const unlisteners: UnlistenFn[] = [];

	async function renderPads() {
		await tick();
		for (let i = 0; i < 8; i++) {
			const canvas = canvases[i];
			const slot = pads[i];
			if (!canvas) continue;
			if (!slot) {
				canvas.getContext("2d")?.clearRect(0, 0, canvas.width, canvas.height);
				continue;
			}
			const state = slot.states[slot.current_state];
			const fallback = slot.action.states[slot.current_state]?.image ?? slot.action.icon;
			if (state) {
				await renderImage(canvas, null, state, fallback, false, false, true, false, false, 0);
			}
		}
	}

	async function triggerHud(targetDevice: string) {
		const currentSeq = ++seq;
		try {
			const profile = await invoke<Profile>("get_selected_profile", { device: targetDevice });
			if (currentSeq !== seq) return;
			profileName = profile.id;
			const offset = activeBank === "B" ? 8 : 0;
			pads = Array.from({ length: 8 }, (_, i) => profile.keys?.[offset + i] ?? null);
		} catch {
			if (currentSeq !== seq) return;
		}

		visible = true;
		await renderPads();
		try {
			await invoke("show_hud");
		} catch {}

		if (hideTimer) clearTimeout(hideTimer);
		if (fadeTimer) clearTimeout(fadeTimer);
		hideTimer = setTimeout(() => {
			if (currentSeq !== seq) return;
			visible = false;
			fadeTimer = setTimeout(async () => {
				if (currentSeq !== seq) return;
				try {
					await invoke("hide_hud");
				} catch {}
			}, 160);
		}, HUD_TIMEOUT_MS);
	}

	onMount(async () => {
		document.documentElement.style.background = "transparent";
		document.body.classList.remove("bg-neutral-800");
		document.body.style.background = "transparent";
		document.body.style.overflow = "hidden";

		try {
			await initPortBase();
		} catch {}

		unlisteners.push(
			await listen<{ device: string; profile: string }>("minilab3_profile_switched", ({ payload }) => {
				deviceId = payload.device;
				profileName = payload.profile;
				triggerHud(payload.device);
			}),
			await listen<{ bank: string }>("minilab3_bank_changed", ({ payload }) => {
				activeBank = payload.bank === "B" ? "B" : "A";
				triggerHud(deviceId);
			}),
		);
	});

	onDestroy(() => {
		if (hideTimer) clearTimeout(hideTimer);
		if (fadeTimer) clearTimeout(fadeTimer);
		for (const unlisten of unlisteners) unlisten();
	});
</script>

<div class="w-screen h-screen flex items-center justify-center p-2 pointer-events-none select-none">
	<div
		class="w-full h-full px-4 py-2.5 flex flex-col justify-between rounded-2xl bg-neutral-900/90 border border-neutral-700/80 shadow-2xl backdrop-blur-md transition-opacity duration-150 {visible
			? 'opacity-100'
			: 'opacity-0'}"
	>
		<div class="flex items-center justify-between text-xs">
			<div class="flex items-center gap-2 min-w-0">
				<span class="font-semibold text-neutral-100 truncate">{profileName}</span>
			</div>
			<span class="px-2 py-0.5 rounded-md bg-blue-500/20 border border-blue-400/40 text-blue-200 font-mono font-semibold text-[11px]">
				Bank {activeBank}
			</span>
		</div>

		<div class="grid grid-cols-8 gap-2 items-center">
			{#each pads as slot, i}
				{@const led = slot?.states[slot.current_state]?.led_colour ?? null}
				<div class="flex flex-col items-center gap-1 min-w-0">
					<div
						class="w-16 h-16 rounded-xl bg-neutral-950/90 border border-neutral-700 overflow-hidden flex items-center justify-center"
						style={led ? `border-color: ${led}; box-shadow: 0 0 8px ${led}55;` : ""}
					>
						<canvas
							bind:this={canvases[i]}
							width={144}
							height={144}
							class="w-full h-full {slot ? '' : 'opacity-0'}"
						/>
					</div>
					<span class="text-[10px] text-neutral-300 truncate max-w-full">
						{#if slot}
							{slot.states[slot.current_state]?.text_override || slot.states[slot.current_state]?.text || slot.action.name}
						{:else}
							P{i + 1}
						{/if}
					</span>
				</div>
			{/each}
		</div>
	</div>
</div>

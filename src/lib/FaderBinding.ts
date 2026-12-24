export type FaderMode =
	| { type: "MasterVolume" }
	| { type: "AppVolume"; process_name: string }
	| { type: "MicVolume" }
	| { type: "DialAdapter"; encoder_position: number; sensitivity: number };

export type FaderBinding = {
	mode: FaderMode;
	soft_takeover: boolean;
	label: string;
};

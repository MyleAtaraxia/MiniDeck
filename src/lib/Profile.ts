import type { ActionInstance } from "./ActionInstance.ts";
import type { FaderBinding } from "./FaderBinding.ts";

export type Profile = {
	device: string;
	id: string;
	keys: (ActionInstance | null)[];
	sliders: (ActionInstance | null)[];
	infobars: (ActionInstance | null)[];
	faders: (FaderBinding | null)[];
	piano_keys: (ActionInstance | null)[];
};

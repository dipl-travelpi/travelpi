// Texts and colours for states, shared by the status cards.

import type { ApState, UplinkState } from '#lib/status.js';

export type Tone = 'good' | 'busy' | 'off' | 'bad';

export const apStates: Record<ApState, { label: string; tone: Tone }> = {
	unavailable: { label: 'Not available', tone: 'off' },
	starting: { label: 'Starting', tone: 'busy' },
	running: { label: 'Running', tone: 'good' },
	stopped: { label: 'Switched off', tone: 'off' },
	failed: { label: 'Failed', tone: 'bad' }
};

export const uplinkStates: Record<UplinkState, { label: string; tone: Tone }> = {
	unavailable: { label: 'No adapter', tone: 'off' },
	disconnected: { label: 'Not connected', tone: 'off' },
	connecting: { label: 'Connecting', tone: 'busy' },
	connected: { label: 'Connected', tone: 'good' },
	failed: { label: 'Failed', tone: 'bad' }
};

/** Text for the result of the connectivity check. */
export function internetLabel(internet: boolean | null): string {
	if (internet === null) return 'Unknown';
	return internet ? 'Reachable' : 'Not reachable';
}

/** Shows a missing value as a dash. */
export function orDash(value: string | number | null): string {
	return value === null ? '–' : String(value);
}

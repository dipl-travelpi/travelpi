// Sections of the travelpid API, version 0 (see api/openapi.yaml).
// Used by the server and the browser. A field without a value is null, never missing.

export type ApState = 'unavailable' | 'starting' | 'running' | 'stopped' | 'failed';

export interface ApStatus {
	interface: string | null;
	state: ApState;
	ssid: string | null;
	channel: number | null;
	subnet: string | null;
	clients: number | null;
	error: string | null;
}

export type UplinkState = 'unavailable' | 'disconnected' | 'connecting' | 'connected' | 'failed';

export interface UplinkStatus {
	interface: string | null;
	state: UplinkState;
	ssid: string | null;
	/** Signal strength in percent, 0 to 100. */
	signal: number | null;
	ipv4: string | null;
	/** Result of the connectivity check; null while unknown. */
	internet: boolean | null;
	error: string | null;
}

export interface Status {
	ap: ApStatus;
	uplink: UplinkStatus;
}

/** Names of the events in /v0/events: one per section. */
export const SECTIONS = ['ap', 'uplink'] as const;

/**
 * Event the dashboard backend sends to the browser when it cannot reach travelpid.
 * It is not part of the travelpid API.
 */
export const UNAVAILABLE_EVENT = 'travelpid_unavailable';

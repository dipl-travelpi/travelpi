// Tests the client against a small fake travelpid on a real Unix socket.

import { describe, expect, it } from 'vitest';
import { UNAVAILABLE_EVENT, type Status } from '#lib/status.js';
import { fakeTravelpid, tempSocket } from './fake-travelpid.js';
import { getStatus, relayEvents, TravelpidUnavailable } from './travelpid.js';

const status: Status = {
	ap: {
		interface: 'wlan0',
		state: 'running',
		ssid: 'TravelPi',
		channel: 6,
		subnet: '10.157.1.0/24',
		clients: 2,
		error: null
	},
	uplink: {
		interface: 'wlan1',
		state: 'connected',
		ssid: 'Hotel-Guest',
		signal: 72,
		ipv4: '192.0.2.15',
		internet: true,
		error: null
	}
};

async function readAll(stream: ReadableStream<Uint8Array>): Promise<string> {
	return new Response(stream).text();
}

describe('getStatus', () => {
	it('reads the status', async () => {
		const socket = await fakeTravelpid((request, response) => {
			expect(request.url).toBe('/v0/status');
			response.setHeader('content-type', 'application/json');
			response.end(JSON.stringify(status));
		});
		expect(await getStatus(socket)).toEqual(status);
	});

	it('fails clearly when travelpid is not running', async () => {
		await expect(getStatus(tempSocket())).rejects.toBeInstanceOf(TravelpidUnavailable);
	});

	it('fails clearly on an error answer', async () => {
		const socket = await fakeTravelpid((_request, response) => {
			response.statusCode = 500;
			response.end('{"code":"internal_error","message":"Internal error"}');
		});
		await expect(getStatus(socket)).rejects.toThrow('travelpid answered 500');
	});
});

describe('relayEvents', () => {
	it('passes the events on and starts with retry', async () => {
		const socket = await fakeTravelpid((_request, response) => {
			response.setHeader('content-type', 'text/event-stream');
			response.write(`event: ap\ndata: ${JSON.stringify(status.ap)}\n\n`);
			response.end(`event: uplink\ndata: ${JSON.stringify(status.uplink)}\n\n`);
		});
		const text = await readAll(relayEvents(new AbortController().signal, socket));
		expect(text.startsWith('retry: 5000\n\n')).toBe(true);
		expect(text).toContain('event: ap\n');
		expect(text).toContain('event: uplink\n');
		expect(text).toContain('"ssid":"Hotel-Guest"');
	});

	it('reports when travelpid is not running', async () => {
		const text = await readAll(relayEvents(new AbortController().signal, tempSocket()));
		expect(text).toContain(`event: ${UNAVAILABLE_EVENT}\n`);
	});

	it('closes the connection to travelpid when the browser goes away', async () => {
		let closed: () => void = () => {};
		const upstreamClosed = new Promise<void>((resolve) => (closed = resolve));
		const socket = await fakeTravelpid((request, response) => {
			response.setHeader('content-type', 'text/event-stream');
			response.write(': open\n\n');
			request.on('close', closed);
		});

		const browser = new AbortController();
		const reader = relayEvents(browser.signal, socket).getReader();
		await reader.read(); // retry line
		await reader.read(); // first line from travelpid: the connection is open
		browser.abort();
		await upstreamClosed;
		expect(true).toBe(true);
	});
});

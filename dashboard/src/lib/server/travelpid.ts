// Client for the API of travelpid on its Unix socket. Server side only: the browser never
// talks to travelpid directly. Uses only node:http, no extra packages.

import http from 'node:http';
import type { Status } from '#lib/status.js';
import { UNAVAILABLE_EVENT } from '#lib/status.js';

/** Socket path on the device, the same default as in travelpid. */
export const DEFAULT_SOCKET = '/run/travelpid/api.sock';

/** How long to wait for an answer to GET /v0/status. */
const STATUS_TIMEOUT_MS = 2000;

/** How long to wait for an answer to a command; travelpid itself answers within 5 seconds. */
const COMMAND_TIMEOUT_MS = 7000;

/** Pause the browser waits before it opens the event stream again (SSE `retry`). */
export const RETRY_MS = 5000;

/** The socket path, from the environment variable TRAVELPID_SOCKET or the default. */
export function socketPath(): string {
	return process.env.TRAVELPID_SOCKET || DEFAULT_SOCKET;
}

/** travelpid could not be reached or gave an unusable answer. */
export class TravelpidUnavailable extends Error {}

/** Reads GET /v0/status. */
export function getStatus(socket: string = socketPath()): Promise<Status> {
	return new Promise((resolve, reject) => {
		const request = http.get(
			{ socketPath: socket, path: '/v0/status', timeout: STATUS_TIMEOUT_MS },
			(response) => {
				if (response.statusCode !== 200) {
					response.resume();
					reject(new TravelpidUnavailable(`travelpid answered ${response.statusCode}`));
					return;
				}
				let body = '';
				response.setEncoding('utf8');
				response.on('data', (chunk: string) => (body += chunk));
				response.on('end', () => {
					try {
						resolve(JSON.parse(body) as Status);
					} catch {
						reject(new TravelpidUnavailable('travelpid sent invalid JSON'));
					}
				});
			}
		);
		request.on('timeout', () => request.destroy(new TravelpidUnavailable('no answer in time')));
		request.on('error', (error) =>
			reject(
				error instanceof TravelpidUnavailable ? error : new TravelpidUnavailable(error.message)
			)
		);
	});
}

/** Sends a command. Resolves with any answer of travelpid, also with an error answer. */
export function postCommand(
	path: string,
	body: string,
	socket: string = socketPath()
): Promise<{ status: number; body: string }> {
	return new Promise((resolve, reject) => {
		const unavailable = (error: Error) => reject(new TravelpidUnavailable(error.message));
		const request = http.request(
			{
				socketPath: socket,
				path,
				method: 'POST',
				headers: { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) },
				timeout: COMMAND_TIMEOUT_MS
			},
			(response) => {
				let answer = '';
				response.setEncoding('utf8');
				response.on('data', (chunk: string) => (answer += chunk));
				response.on('end', () => resolve({ status: response.statusCode ?? 502, body: answer }));
				response.on('error', unavailable);
			}
		);
		request.on('timeout', () => request.destroy(new Error('no answer in time')));
		request.on('error', unavailable);
		request.end(body);
	});
}

/**
 * Relays GET /v0/events of travelpid as a stream for the browser.
 *
 * - It starts with `retry`, so the browser reconnects after RETRY_MS when the stream ends.
 * - The events of travelpid are passed on unchanged.
 * - If travelpid cannot be reached, it sends one UNAVAILABLE_EVENT and ends; the browser then
 *   tries again.
 * - When the browser goes away (`signal`), the connection to travelpid is closed too.
 */
export function relayEvents(
	signal: AbortSignal,
	socket: string = socketPath()
): ReadableStream<Uint8Array> {
	const encoder = new TextEncoder();
	let upstream: http.ClientRequest | undefined;
	let done = false;

	return new ReadableStream<Uint8Array>({
		start(controller) {
			const send = (text: string) => {
				if (!done) controller.enqueue(encoder.encode(text));
			};
			const finish = () => {
				if (done) return;
				done = true;
				controller.close();
			};
			const unavailable = (reason: string) => {
				send(`event: ${UNAVAILABLE_EVENT}\ndata: ${JSON.stringify({ reason })}\n\n`);
				finish();
			};

			send(`retry: ${RETRY_MS}\n\n`);

			upstream = http.get({ socketPath: socket, path: '/v0/events' }, (response) => {
				if (response.statusCode !== 200) {
					response.resume();
					unavailable(`travelpid answered ${response.statusCode}`);
					return;
				}
				response.on('data', (chunk: Buffer) => send(chunk.toString('utf8')));
				response.on('end', finish);
				response.on('error', () => unavailable('connection to travelpid lost'));
			});
			upstream.on('error', (error) => unavailable(error.message));

			signal.addEventListener('abort', () => {
				done = true;
				upstream?.destroy();
			});
		},
		cancel() {
			done = true;
			upstream?.destroy();
		}
	});
}

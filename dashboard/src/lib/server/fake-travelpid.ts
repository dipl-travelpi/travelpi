// For tests only: a small fake travelpid on a real Unix socket, removed after each test.

import http from 'node:http';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach } from 'vitest';

const cleanups: (() => void)[] = [];
afterEach(() => cleanups.splice(0).forEach((cleanup) => cleanup()));

/** A socket path on which nobody listens. */
export function tempSocket(): string {
	const folder = mkdtempSync(join(tmpdir(), 'travelpid-test-'));
	cleanups.push(() => rmSync(folder, { recursive: true, force: true }));
	return join(folder, 'api.sock');
}

export async function fakeTravelpid(handler: http.RequestListener): Promise<string> {
	const socket = tempSocket();
	const server = http.createServer(handler);
	await new Promise<void>((resolve) => server.listen(socket, resolve));
	cleanups.push(() => {
		server.closeAllConnections();
		server.close();
	});
	return socket;
}

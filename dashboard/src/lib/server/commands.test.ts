import type http from 'node:http';
import { describe, expect, it } from 'vitest';
import { relayCommand } from './commands.js';
import { fakeTravelpid, tempSocket } from './fake-travelpid.js';

const BODY = '{"ssid":"Hotel-Guest","password":"made-up-password"}';

function post(body = '', type: string | null = 'application/json'): Request {
	const request = new Request('http://localhost/', { method: 'POST', body });
	request.headers.delete('content-type');
	if (type) request.headers.set('content-type', type);
	return request;
}

/** Fails the test if the command reaches travelpid. */
const unexpected: http.RequestListener = () => {
	throw new Error('travelpid must not be asked');
};

describe('relayCommand', () => {
	it('passes the body on and returns 202 without a body', async () => {
		let received = {};
		const socket = await fakeTravelpid(async (request, response) => {
			let body = '';
			for await (const chunk of request) body += chunk;
			const { method, url, headers } = request;
			received = { method, url, type: headers['content-type'], body };
			response.statusCode = 202;
			response.end();
		});
		const answer = await relayCommand('uplink', 'connect', post(BODY), socket);
		expect(received).toEqual({
			method: 'POST',
			url: '/v0/uplink/connect',
			type: 'application/json',
			body: BODY
		});
		expect(answer.status).toBe(202);
		expect(await answer.text()).toBe('');
	});

	it('returns errors of travelpid unchanged', async () => {
		const error = { code: 'not_possible', message: 'Wi-Fi adapter is not ready' };
		const socket = await fakeTravelpid((_request, response) => {
			response.statusCode = 409;
			response.end(JSON.stringify(error));
		});
		const answer = await relayCommand('uplink', 'disconnect', post(), socket);
		expect(answer.status).toBe(409);
		expect(await answer.json()).toEqual(error);
	});

	it('says so when travelpid is not running', async () => {
		const answer = await relayCommand('uplink', 'disconnect', post(), tempSocket());
		expect(answer.status).toBe(503);
		expect((await answer.json()).code).toBe('travelpid_unavailable');
	});

	it('offers only the listed commands', async () => {
		const socket = await fakeTravelpid(unexpected);
		for (const [section, command] of [
			['uplink', 'format'],
			['..', 'status'],
			['uplink', 'connect?x=1']
		]) {
			const answer = await relayCommand(section, command, post(), socket);
			expect(answer.status).toBe(404);
		}
	});

	it('refuses what another website could send', async () => {
		const socket = await fakeTravelpid(unexpected);
		for (const type of [null, 'text/plain', 'application/x-www-form-urlencoded']) {
			const answer = await relayCommand('uplink', 'disconnect', post('', type), socket);
			expect(answer.status).toBe(415);
		}
	});
});

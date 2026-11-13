// GET /api/events: the live status for the browser, relayed from travelpid (SSE).

import { relayEvents } from '#lib/server/travelpid.js';
import type { RequestHandler } from './$types';

export const GET: RequestHandler = ({ request }) => {
	return new Response(relayEvents(request.signal), {
		headers: {
			'content-type': 'text/event-stream',
			'cache-control': 'no-cache',
			// Keep proxies from buffering the stream.
			'x-accel-buffering': 'no'
		}
	});
};

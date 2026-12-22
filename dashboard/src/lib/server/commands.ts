// Commands from the browser to travelpid. The checks of the values are done by travelpid;
// this file decides only which commands the browser may give at all.

import { postCommand, socketPath, TravelpidUnavailable } from './travelpid.js';

/** Commands the dashboard offers. A new command of travelpid must be added here on purpose. */
const COMMANDS: ReadonlySet<string> = new Set(['uplink/connect', 'uplink/disconnect']);

/**
 * Passes a command on and returns the answer of travelpid unchanged: 202 without a body, or an
 * error with `code` and `message` (see api/openapi.yaml). Errors of the dashboard itself have
 * the same form.
 */
export async function relayCommand(
	section: string,
	command: string,
	request: Request,
	socket: string = socketPath()
): Promise<Response> {
	const name = `${section}/${command}`;
	if (!COMMANDS.has(name)) {
		return errorResponse(404, 'not_found', 'No such command');
	}
	// Another website open in the same browser can send requests here too, but not with this
	// content type: the browser would ask for permission first (CORS preflight), and the
	// dashboard never gives it. So this is required even for commands without a body.
	const type = request.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
	if (type !== 'application/json') {
		return errorResponse(415, 'unsupported_media_type', 'Commands need application/json');
	}

	try {
		const answer = await postCommand(`/v0/${name}`, await request.text(), socket);
		return new Response(answer.body || null, {
			status: answer.status,
			headers: answer.body ? { 'content-type': 'application/json' } : {}
		});
	} catch (error) {
		if (!(error instanceof TravelpidUnavailable)) throw error;
		return errorResponse(503, 'travelpid_unavailable', 'The system service does not answer');
	}
}

function errorResponse(status: number, code: string, message: string): Response {
	return Response.json({ code, message }, { status });
}

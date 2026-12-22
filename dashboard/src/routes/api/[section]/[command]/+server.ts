// POST /api/<section>/<command>: a command from the browser, relayed to travelpid.

import { relayCommand } from '#lib/server/commands.js';
import type { RequestHandler } from './$types';

export const POST: RequestHandler = ({ params, request }) =>
	relayCommand(params.section, params.command, request);

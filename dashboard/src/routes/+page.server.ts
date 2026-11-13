// The status page is rendered on the server with the current state, so it is complete
// before any script runs. Live updates follow over /api/events.

import { getStatus } from '#lib/server/travelpid.js';
import type { PageServerLoad } from './$types';

export const load: PageServerLoad = async () => {
	try {
		return { status: await getStatus(), error: null };
	} catch (error) {
		return { status: null, error: error instanceof Error ? error.message : String(error) };
	}
};

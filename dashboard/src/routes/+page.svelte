<script lang="ts">
	import { onMount } from 'svelte';
	import { apStates, internetLabel, orDash, uplinkStates } from '#lib/labels.js';
	import { SECTIONS, UNAVAILABLE_EVENT, type Status } from '#lib/status.js';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	// Sections from the event stream replace the ones rendered by the server. They are kept
	// one by one, so the page also fills up if travelpid was not reachable at first.
	let live = $state<Partial<Status>>({});
	let connected = $state(false);
	let problem = $state<string | null>(null);

	const status = $derived.by((): Status | null => {
		const ap = live.ap ?? data.status?.ap;
		const uplink = live.uplink ?? data.status?.uplink;
		return ap && uplink ? { ap, uplink } : null;
	});
	const message = $derived(problem ?? (status ? null : data.error));

	onMount(() => {
		const events = new EventSource('/api/events');

		for (const section of SECTIONS) {
			events.addEventListener(section, (event) => {
				live = { ...live, [section]: JSON.parse(event.data) };
				connected = true;
				problem = null;
			});
		}
		events.addEventListener(UNAVAILABLE_EVENT, () => {
			connected = false;
			problem = 'The system service travelpid cannot be reached. Trying again …';
		});
		events.onerror = () => {
			connected = false;
		};

		return () => events.close();
	});
</script>

<svelte:head>
	<title>TravelPi – Status</title>
</svelte:head>

<main>
	<header>
		<h1>TravelPi</h1>
		<p class="live" class:on={connected} aria-live="polite">
			{connected ? 'Live' : 'Not live'}
		</p>
	</header>

	{#if message}
		<p class="message" role="alert">{message}</p>
	{/if}

	{#if status}
		<div class="cards">
			<section class="card" aria-labelledby="ap-title">
				<h2 id="ap-title">Own Wi-Fi</h2>
				<p class="badge {apStates[status.ap.state].tone}">{apStates[status.ap.state].label}</p>
				<dl>
					<dt>Network name</dt>
					<dd>{orDash(status.ap.ssid)}</dd>
					<dt>Devices</dt>
					<dd>{orDash(status.ap.clients)}</dd>
					<dt>Channel</dt>
					<dd>{orDash(status.ap.channel)}</dd>
					<dt>Address range</dt>
					<dd>{orDash(status.ap.subnet)}</dd>
					<dt>Interface</dt>
					<dd>{orDash(status.ap.interface)}</dd>
				</dl>
				{#if status.ap.error}
					<p class="error">{status.ap.error}</p>
				{/if}
			</section>

			<section class="card" aria-labelledby="uplink-title">
				<h2 id="uplink-title">Internet source</h2>
				<p class="badge {uplinkStates[status.uplink.state].tone}">
					{uplinkStates[status.uplink.state].label}
				</p>
				<dl>
					<dt>Network name</dt>
					<dd>{orDash(status.uplink.ssid)}</dd>
					<dt>Signal</dt>
					<dd>{status.uplink.signal === null ? '–' : `${status.uplink.signal} %`}</dd>
					<dt>Internet</dt>
					<dd>{internetLabel(status.uplink.internet)}</dd>
					<dt>Address</dt>
					<dd>{orDash(status.uplink.ipv4)}</dd>
					<dt>Interface</dt>
					<dd>{orDash(status.uplink.interface)}</dd>
				</dl>
				{#if status.uplink.error}
					<p class="error">{status.uplink.error}</p>
				{/if}
			</section>
		</div>
	{/if}
</main>

<style>
	:global(body) {
		margin: 0;
		font-family: system-ui, sans-serif;
		background: #f4f5f7;
		color: #1c1f24;
	}
	main {
		max-width: 52rem;
		margin: 0 auto;
		padding: 1rem;
	}
	header {
		display: flex;
		align-items: center;
		justify-content: space-between;
	}
	h1 {
		font-size: 1.5rem;
	}
	.live {
		font-size: 0.875rem;
		color: #6b7280;
	}
	.live::before {
		content: '● ';
	}
	.live.on {
		color: #15803d;
	}
	.message {
		padding: 0.75rem 1rem;
		border-radius: 0.5rem;
		background: #fef3c7;
	}
	.cards {
		display: grid;
		gap: 1rem;
		grid-template-columns: repeat(auto-fit, minmax(16rem, 1fr));
	}
	.card {
		padding: 1rem 1.25rem;
		border-radius: 0.75rem;
		background: #fff;
		box-shadow: 0 1px 3px rgb(0 0 0 / 0.08);
	}
	h2 {
		margin: 0 0 0.5rem;
		font-size: 1.125rem;
	}
	.badge {
		display: inline-block;
		margin: 0 0 0.75rem;
		padding: 0.125rem 0.625rem;
		border-radius: 999px;
		font-size: 0.875rem;
		font-weight: 600;
	}
	.good {
		background: #dcfce7;
		color: #166534;
	}
	.busy {
		background: #dbeafe;
		color: #1e40af;
	}
	.off {
		background: #e5e7eb;
		color: #374151;
	}
	.bad {
		background: #fee2e2;
		color: #991b1b;
	}
	dl {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 0.375rem 1rem;
		margin: 0;
	}
	dt {
		color: #6b7280;
	}
	dd {
		margin: 0;
		font-variant-numeric: tabular-nums;
	}
	.error {
		margin: 0.75rem 0 0;
		color: #991b1b;
	}
</style>

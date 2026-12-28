// The HTTP server around index.js: loopback only, behind nginx (deploy/). No dependencies.
import { createServer } from "node:http";
import { pathToFileURL } from "node:url";

import { homepage } from "./home.js";
import { handle, MISS_TTL, TTL } from "./index.js";

const ORIGIN = "https://listen.sc";
const PORT = Number(process.env.PORT) || 8741;
/** Addresses remembered, and looked up at SoundCloud at the same time. */
const KEEP = 5000;
const AT_ONCE = 16;
const TIMEOUT = 5000;

/**
 * A fetch that remembers: what SoundCloud said for TTL, that it isn't there for MISS_TTL,
 * failures not at all. The same address asked about twice at once is one request.
 */
export function remembering(fetcher = fetch, now = Date.now) {
	const known = new Map();
	const asking = new Map();
	const ask = async (url) => {
		const r = await fetcher(url, { signal: AbortSignal.timeout(TIMEOUT) });
		const answer = { status: r.status, body: await r.text() };
		if (r.ok || r.status === 404) {
			known.delete(url);
			known.set(url, { ...answer, until: now() + (r.ok ? TTL : MISS_TTL) * 1000 });
			if (known.size > KEEP) known.delete(known.keys().next().value);
		}
		return answer;
	};
	return async (url) => {
		let answer = known.get(url);
		if (!answer || answer.until <= now()) {
			if (!asking.has(url)) {
				// Too many at once: a page without the title, rather than a queue.
				if (asking.size >= AT_ONCE) throw new Error("busy");
				asking.set(url, ask(url).finally(() => asking.delete(url)));
			}
			answer = await asking.get(url);
		}
		return new Response(answer.body, { status: answer.status });
	};
}

export function serve(fetcher = remembering(), home = homepage()) {
	return createServer(async (req, res) => {
		try {
			// The address is ours whatever the Host header says.
			const path = req.url.startsWith("/") ? req.url : "/";
			const request = new Request(ORIGIN + path, { method: req.method });
			const reads = req.method === "GET" || req.method === "HEAD";
			const r = (reads && (await home(new URL(request.url)))) || (await handle(request, fetcher));
			const body = Buffer.from(await r.arrayBuffer());
			res.writeHead(r.status, { ...Object.fromEntries(r.headers), "content-length": body.length });
			res.end(req.method === "HEAD" ? undefined : body);
		} catch {
			res.writeHead(400, { "content-type": "text/plain" });
			res.end("Bad request.");
		}
	});
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const server = serve().listen(PORT, "127.0.0.1");
	process.on("SIGTERM", () => server.close(() => process.exit(0)));
}

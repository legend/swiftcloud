// listen.sc: SwiftCloud's share links. `listen.sc/<path>` is `soundcloud.com/<path>`:
// the page opens it in SwiftCloud (swiftcloud://open?url=…), or on SoundCloud for anyone
// without the app, and tells chat apps (Discord, iMessage, Slack…) what it is, with the
// title, uploader and artwork SoundCloud's own oEmbed gives. Nothing is stored.

const SOUNDCLOUD = "https://soundcloud.com/";
const OEMBED = "https://soundcloud.com/oembed";
const ICON = "https://legend.github.io/swiftcloud/icon.png";
const GET_IT = "https://github.com/legend/swiftcloud/releases/latest";
const HOME = "https://github.com/legend/swiftcloud";
/** How long an answer is kept, at Cloudflare and in browsers. */
const TTL = 6 * 3600;
/** And a "not there" or a failure: SoundCloud may just have been busy. */
const MISS_TTL = 60;

/** The soundcloud.com path a listen.sc path stands for, or null. The same rule as the page's. */
export function soundcloudPath(pathname) {
	let path;
	try {
		path = decodeURIComponent(pathname);
	} catch {
		return null;
	}
	path = path.replace(/^\/+/, "").replace(/\/+$/, "");
	const ok = /^[A-Za-z0-9._~\-\/%]+$/.test(path) && !path.includes("..") && path.length < 400;
	return ok ? path : null;
}

export function soundcloudUrl(path) {
	return SOUNDCLOUD + path.split("/").map(encodeURIComponent).join("/");
}

/** What SoundCloud says the address is: { title, author, authorPath, image } or null. */
export async function describe(path, fetcher = fetch) {
	const url = `${OEMBED}?format=json&url=${encodeURIComponent(soundcloudUrl(path))}`;
	let r;
	try {
		r = await fetcher(url, {
			cf: { cacheEverything: true, cacheTtlByStatus: { "200-299": TTL, "404": MISS_TTL, "400-403": -1, "405-599": -1 } },
		});
	} catch {
		return null;
	}
	if (!r.ok) return null;
	let d;
	try {
		d = await r.json();
	} catch {
		return null;
	}
	const author = typeof d.author_name === "string" ? d.author_name : "";
	let title = typeof d.title === "string" ? d.title : "";
	// oEmbed's title is "<title> by <uploader>".
	if (author && title.endsWith(` by ${author}`)) title = title.slice(0, -` by ${author}`.length);
	let image = typeof d.thumbnail_url === "string" && d.thumbnail_url.startsWith("https://") ? d.thumbnail_url : null;
	let authorPath = null;
	if (typeof d.author_url === "string" && d.author_url.startsWith(SOUNDCLOUD)) {
		authorPath = soundcloudPath(new URL(d.author_url).pathname);
	}
	return title ? { title, author, authorPath, image } : null;
}

const escape = (s) =>
	String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

export function page(origin, path, meta) {
	const here = `${origin}/${path}`;
	const title = meta ? meta.title : "Open in SwiftCloud";
	const description = meta && meta.author ? `${meta.author} · Listen in SwiftCloud` : "Listen in SwiftCloud";
	const tags = [
		`<meta property="og:site_name" content="SwiftCloud">`,
		`<meta property="og:type" content="website">`,
		`<meta property="og:url" content="${escape(here)}">`,
		`<meta property="og:title" content="${escape(title)}">`,
		`<meta property="og:description" content="${escape(description)}">`,
		`<meta name="description" content="${escape(description)}">`,
		...(meta && meta.image
			? [
					`<meta property="og:image" content="${escape(meta.image)}">`,
					`<meta property="og:image:width" content="500">`,
					`<meta property="og:image:height" content="500">`,
					`<meta name="twitter:card" content="summary_large_image">`,
				]
			: [`<meta name="twitter:card" content="summary">`]),
		// Discord takes the uploader line and the site name from here.
		`<link rel="alternate" type="application/json+oembed" href="${escape(`${origin}/oembed?url=${encodeURIComponent(here)}`)}" title="${escape(title)}">`,
	].join("\n");
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<meta name="referrer" content="no-referrer">
<title>${escape(meta ? `${title}${meta.author ? ` · ${meta.author}` : ""}` : title)}</title>
<link rel="icon" href="${ICON}">
${tags}
<style>
  :root { color-scheme: light dark; --fg: #1d1d1f; --dim: #6e6e73; --bg: #f5f5f7; --card: #fff; --accent: #ff5500; }
  @media (prefers-color-scheme: dark) { :root { --fg: #f5f5f7; --dim: #a1a1a6; --bg: #000; --card: #1c1c1e; } }
  * { box-sizing: border-box; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--fg);
         font: 15px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; }
  main { width: min(420px, calc(100vw - 32px)); padding: 32px 28px; border-radius: 18px; background: var(--card);
         text-align: center; box-shadow: 0 8px 30px rgb(0 0 0 / .08); }
  img.icon { width: 72px; height: 72px; }
  img.art { width: 160px; height: 160px; border-radius: 10px; object-fit: cover; }
  h1 { font-size: 20px; margin: 14px 0 4px; }
  #what { color: var(--dim); margin: 0 0 22px; word-break: break-word; }
  a.button { display: block; padding: 11px 16px; border-radius: 10px; text-decoration: none; font-weight: 600; margin-top: 10px; }
  #open { background: var(--accent); color: #fff; }
  #web { color: var(--fg); background: rgb(127 127 127 / .14); }
  p.small { color: var(--dim); font-size: 13px; margin: 20px 0 0; }
  p.small a { color: inherit; }
</style>
</head>
<body>
<main>
  ${meta && meta.image ? `<img class="art" src="${escape(meta.image)}" alt="">` : `<img class="icon" src="${ICON}" alt="">`}
  <h1 id="title">${escape(meta ? title : "Opening in SwiftCloud…")}</h1>
  <p id="what">${escape(meta ? meta.author || `soundcloud.com/${path}` : `soundcloud.com/${path}`)}</p>
  <a class="button" id="open" href="${escape(`swiftcloud://open?url=${encodeURIComponent(soundcloudUrl(path))}`)}">Open in SwiftCloud</a>
  <a class="button" id="web" href="${escape(soundcloudUrl(path))}">Listen on SoundCloud</a>
  <p class="small" id="later" hidden></p>
  <p class="small">Don't have SwiftCloud? <a href="${GET_IT}">Get it for Mac, Windows and Linux</a>.</p>
</main>
<script>${SCRIPT}</script>
</body>
</html>`;
}

// The page's behaviour (the same as site/open/, which this replaces).
//
// A page can't tell whether an app is installed, so: a browser that has opened SwiftCloud
// from here before (remembered) only tries the app. Any other tries it and goes on to
// SoundCloud after a few seconds, unless the visitor does anything on the page or the app
// takes the focus (it opened). Leaving early would dismiss Chrome's "Open SwiftCloud?"
// prompt, hence the wait; answering the prompt with the app there takes the focus and stays
// here, and the tab closes once the browser is back in front (browsers allow that only for a
// tab whose sole page this is; otherwise it says so). A focus back within a moment is the
// browser's own prompt closing: watch again for the app. Not in Safari, whose "can't open"
// alert, for anyone without the app, looks the same.
const SCRIPT = `
(function () {
  var WAIT = 5, KEY = "swiftcloud.hasApp";
  var open = document.getElementById("open"), later = document.getElementById("later");
  var title = document.getElementById("title");
  var app = open.getAttribute("href"), web = document.getElementById("web").getAttribute("href");
  function remember() { try { localStorage.setItem(KEY, "1"); } catch (e) {} }
  var known = false;
  try { known = localStorage.getItem(KEY) === "1"; } catch (e) {}
  open.addEventListener("click", remember);
  var timer = null, started = Date.now();
  function stop() { if (timer === null) return; clearInterval(timer); timer = null; later.hidden = true; }
  if (!known) {
    var left = WAIT;
    var tell = function () { later.textContent = "Going to SoundCloud in " + left + " s…"; };
    tell(); later.hidden = false;
    timer = setInterval(function () {
      left -= 1;
      if (left > 0) { tell(); return; }
      stop();
      location.replace(web);
    }, 1000);
    ["pointerdown", "keydown", "wheel", "touchstart"].forEach(function (e) {
      addEventListener(e, stop, { once: true, passive: true });
    });
  }
  var watching = document.hasFocus() && !document.hidden, leftAt = 0;
  function away() {
    if (!watching) return;
    watching = false;
    if (Date.now() - started < 4000) { remember(); leftAt = Date.now(); title.textContent = "Opened in SwiftCloud"; }
    stop();
  }
  var safari = /^((?!chrome|chromium|crios|fxios|edg|android).)*safari/i.test(navigator.userAgent);
  addEventListener("focus", function () {
    if (!leftAt) return;
    if (Date.now() - leftAt < 1500) { leftAt = 0; watching = true; started = Date.now(); return; }
    if (!safari) window.close();
    later.textContent = "You can close this tab.";
    later.hidden = false;
  });
  open.addEventListener("click", function () { watching = true; started = Date.now(); });
  addEventListener("blur", away);
  document.addEventListener("visibilitychange", function () { if (document.hidden) away(); });
  location.href = app;
})();
`;

function notFound() {
	return new Response("Not a SoundCloud link.", {
		status: 404,
		headers: { "content-type": "text/plain; charset=utf-8" },
	});
}

const cached = { "cache-control": `public, max-age=${TTL}` };
const missed = { "cache-control": `public, max-age=${MISS_TTL}` };

export async function handle(request, fetcher = fetch) {
	const url = new URL(request.url);
	if (request.method !== "GET" && request.method !== "HEAD") return new Response(null, { status: 405 });
	if (url.pathname === "/") return Response.redirect(HOME, 302);
	if (url.pathname === "/favicon.ico") return Response.redirect(ICON, 301);
	if (url.pathname === "/robots.txt") {
		// Every chat app may read the pages for previews; search engines are told not to list
		// them by the pages themselves (noindex).
		return new Response("User-agent: *\nAllow: /\n", {
			headers: { "content-type": "text/plain", ...cached },
		});
	}
	if (url.pathname === "/oembed") {
		// For a listen.sc page: what Discord shows above the title.
		const target = url.searchParams.get("url");
		let path = null;
		try {
			const t = new URL(target);
			if (t.origin === url.origin) path = soundcloudPath(t.pathname);
		} catch {}
		if (!path) return notFound();
		const meta = await describe(path, fetcher);
		if (!meta) return notFound();
		const body = {
			version: "1.0",
			type: "link",
			title: meta.title,
			provider_name: "SwiftCloud",
			provider_url: url.origin,
			...(meta.author ? { author_name: meta.author } : {}),
			...(meta.authorPath ? { author_url: `${url.origin}/${meta.authorPath}` } : {}),
			...(meta.image ? { thumbnail_url: meta.image, thumbnail_width: 500, thumbnail_height: 500 } : {}),
		};
		return new Response(JSON.stringify(body), {
			headers: { "content-type": "application/json; charset=utf-8", ...cached },
		});
	}
	const path = soundcloudPath(url.pathname);
	if (!path) return notFound();
	const meta = await describe(path, fetcher);
	return new Response(page(url.origin, path, meta), {
		headers: {
			"content-type": "text/html; charset=utf-8",
			"referrer-policy": "no-referrer",
			"x-content-type-options": "nosniff",
			...(meta ? cached : missed),
		},
	});
}

export default {
	fetch(request) {
		return handle(request);
	},
};

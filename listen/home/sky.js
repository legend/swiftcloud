// The sky behind the page: a small canvas, scaled up, drawn with ordered dithering. Its
// time of day (0 morning … 1 night) and drift follow the page's scroll.

export const BAYER = (() => {
	// The 8×8 threshold matrix, 0…1.
	let m = [[0]];
	for (let n = 1; n < 8; n *= 2) {
		const next = Array.from({ length: n * 2 }, () => []);
		for (let y = 0; y < n; y++)
			for (let x = 0; x < n; x++) {
				const v = m[y][x] * 4;
				next[y][x] = v;
				next[y][x + n] = v + 2;
				next[y + n][x] = v + 3;
				next[y + n][x + n] = v + 1;
			}
		m = next;
	}
	return Float32Array.from(m.flat(), (v) => (v + 0.5) / 64);
})();

export function random(seed) {
	let s = seed >>> 0;
	return () => {
		s = (s + 0x6d2b79f5) >>> 0;
		let t = Math.imul(s ^ (s >>> 15), 1 | s);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}

const hex = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
const row = (s) => s.split(" ").map((c) => hex(`#${c}`));

// Top of the sky … horizon, and a cloud's light … shade, by time of day.
const HOURS = [
	{ at: 0.0, sky: row("69B0FA 84C0FB 9FCFFC B9DEFD D3EBFE EAF6FF"), cloud: row("FFFFFF F3FAFF D3E9FC AFD5F6") },
	{ at: 0.24, sky: row("5FA9F8 7EBBFA 9BCBFB B9DCFC D8E9F8 FCEFD9"), cloud: row("FFFFFF FFF7EA E3E6F5 B4CDF0") },
	{ at: 0.42, sky: row("86B0F1 A6B9EE CBC2E6 EFC8CC FFD0A8 FFE2B0"), cloud: row("FFF8EA FFE2C6 F6BDB4 C9A2CF") },
	{ at: 0.54, sky: row("4B3D9E 80449F BD4F97 EE6A7B FF9058 FFC568"), cloud: row("FFC79A F0859A AE57A2 66408F") },
	{ at: 0.66, sky: row("1C1E5A 28276E 3F3384 5F3F92 8A4F96 B9668F"), cloud: row("8468B8 6353A6 483F8E 313075") },
	{ at: 1.0, sky: row("0A0E31 0E133D 131A4A 1A2259 22306C 2E4181"), cloud: row("4E58AC 3D4595 2D3379 20255E") },
];

function hour(t) {
	let i = 0;
	while (i < HOURS.length - 2 && t > HOURS[i + 1].at) i++;
	const a = HOURS[i];
	const b = HOURS[i + 1];
	const k = Math.min(1, Math.max(0, (t - a.at) / (b.at - a.at)));
	const mix = (p, q) => p.map((c, j) => pack(c.map((v, n) => Math.round(v + (q[j][n] - v) * k))));
	return { sky: mix(a.sky, b.sky), cloud: mix(a.cloud, b.cloud) };
}

// Little-endian ABGR, as ImageData's buffer has it.
const pack = ([r, g, b]) => ((255 << 24) | (b << 16) | (g << 8) | r) >>> 0;

/** A puff: overlapping balls cut off by a flat base, each pixel's light 0…1 (-1 outside). */
function puff(rand, wide) {
	const n = 4 + Math.floor(rand() * 2);
	const R = wide * 0.23;
	const peak = 0.36 + rand() * 0.28;
	const balls = [];
	for (let i = 0; i < n; i++) {
		const f = i / (n - 1);
		const hump = Math.exp(-(((f - peak) / 0.34) ** 2));
		const r = R * (0.5 + 0.55 * hump + 0.1 * rand());
		balls.push([wide * (0.14 + 0.72 * f), -r * (0.5 + 0.55 * hump), r]);
	}
	const left = Math.floor(Math.min(...balls.map(([x, , r]) => x - r)));
	const top = Math.floor(Math.min(...balls.map(([, y, r]) => y - r)));
	const w = Math.ceil(Math.max(...balls.map(([x, , r]) => x + r))) - left + 1;
	const h = -top;
	const light = new Float32Array(w * h).fill(-1);
	for (let y = 0; y < h; y++)
		for (let x = 0; x < w; x++) {
			let near = 0;
			let v = -1;
			for (const [cx, cy, r] of balls) {
				const dx = (x + left - cx) / r;
				const dy = (y + top - cy) / r;
				const z = 1 - dx * dx - dy * dy;
				if (z <= 0) continue;
				const height = Math.sqrt(z) * r;
				if (height > near) {
					near = height;
					v = 0.46 + 0.5 * (-0.25 * dx - 0.7 * dy + 0.4 * Math.sqrt(z));
				}
			}
			if (v >= 0) light[y * w + x] = Math.min(1, Math.max(0, v - 0.22 * (y / h) ** 2));
		}
	return { w, h, light };
}

export class Sky {
	constructor(canvas) {
		this.canvas = canvas;
		this.ctx = canvas.getContext("2d", { alpha: false });
		this.time = 0;
		this.scroll = 0;
		this.bank = 0;
		this.still = matchMedia("(prefers-reduced-motion: reduce)");
		const rand = random(11);
		this.clouds = Array.from({ length: 9 }, (_, i) => {
			const depth = 0.3 + 0.7 * ((i * 0.37) % 1);
			return { puff: puff(rand, Math.round(38 + depth * 72)), x: rand(), y: (i + rand() * 0.6) / 9, depth };
		}).sort((a, b) => a.depth - b.depth);
		this.floor = Array.from({ length: 14 }, (_, i) => ({ puff: puff(rand, Math.round(90 + rand() * 50)), x: (i % 7) / 6, back: i < 7 }));
		this.stars = Array.from({ length: 95 }, () => [rand(), rand() * 0.86, rand(), rand()]);
		this.resize();
		addEventListener("resize", () => this.resize());
		document.addEventListener("visibilitychange", () => this.wake());
		this.wake();
	}

	resize() {
		const { innerWidth: w, innerHeight: h } = window;
		this.pixel = w < 700 ? 3 : w > 1800 ? 5 : 4;
		this.canvas.width = Math.ceil(w / this.pixel);
		this.canvas.height = Math.ceil(h / this.pixel) + 1;
		this.canvas.style.width = `${this.canvas.width * this.pixel}px`;
		this.canvas.style.height = `${this.canvas.height * this.pixel}px`;
		this.image = this.ctx.createImageData(this.canvas.width, this.canvas.height);
		this.px = new Uint32Array(this.image.data.buffer);
		this.draw();
	}

	/** Follows the page: drawn at the next frame. */
	set({ time, scroll, bank }) {
		this.time = time;
		this.scroll = scroll;
		this.bank = bank;
		if (!this.asked) {
			this.asked = requestAnimationFrame(() => {
				this.asked = 0;
				this.draw();
			});
		}
	}

	/** The clouds drift on their own at a lazy ten frames a second; not in a hidden tab. */
	wake() {
		clearTimeout(this.timer);
		if (document.hidden) return;
		if (!this.still.matches) this.draw();
		this.timer = setTimeout(() => this.wake(), 100);
	}

	draw() {
		const { width: W, height: H } = this.canvas;
		const { px, time: t } = this;
		const now = this.still.matches ? 0 : performance.now() / 1000;
		const { sky, cloud } = hour(t);
		const steps = sky.length - 1;

		// The sun goes down behind the page's middle; the moon comes up after it.
		const sun = { x: W * 0.5, y: H * (0.15 + Math.max(0, t - 0.1) * 1.72), r: 13 + 13 * Math.min(1, t / 0.54) };
		const moon = { x: Math.min(W * 0.945, W - 15), y: H * (0.2 + Math.max(0, 0.92 - t) * 2.4), r: 11 };
		const glow = sun.r * 5;
		const sunOn = sun.y < H + glow;
		for (let y = 0, i = 0; y < H; y++) {
			const base = (y / H) * steps;
			const b = (y & 7) << 3;
			const dy = y - sun.y;
			for (let x = 0; x < W; x++, i++) {
				let v = base;
				if (sunOn) {
					const dx = x - sun.x;
					const d = Math.sqrt(dx * dx + dy * dy);
					if (d < glow) v += (1 - d / glow) * 2.6;
				}
				const k = (v + BAYER[b | (x & 7)]) | 0;
				px[i] = sky[k > steps ? steps : k];
			}
		}

		const night = Math.min(1, Math.max(0, (t - 0.56) / 0.2));
		if (night > 0) {
			for (const [sx, sy, when, size] of this.stars) {
				if (when > night) continue;
				if (Math.sin(now * (0.6 + size) + when * 40) < -0.72) continue;
				const x = (sx * W) | 0;
				const y = ((sy * H - this.scroll * 0.006 + H * 4) % H) | 0;
				this.dot(x, y, size > 0.8 ? 0xffffffff : 0xffe9b9a4);
				if (size > 0.93) for (const [a, c] of [[1, 0], [-1, 0], [0, 1], [0, -1]]) this.dot(x + a, y + c, 0xffc98f86);
			}
		}
		if (sunOn) this.disc(sun, t < 0.36 ? pack([255, 250, 224]) : pack([255, 244, 196]));
		if (moon.y < H + 20) this.disc(moon, pack([255, 246, 220]), { x: moon.x - 5, y: moon.y - 3, r: 10 });

		for (const c of this.clouds) {
			const span = W + c.puff.w * 2;
			const x = ((c.x * span + now * (0.5 + c.depth * 1.6) + 1e5 * span) % span) - c.puff.w;
			const tall = H + c.puff.h * 2;
			const y = ((((c.y * tall - (this.scroll / this.pixel) * (0.05 + c.depth * 0.16)) % tall) + tall) % tall) - c.puff.h;
			this.stamp(c.puff, x | 0, y | 0, cloud);
		}
		// The sea of clouds at the end of the page.
		if (this.bank > 0) {
			for (const f of this.floor) {
				const rise = this.bank * (f.back ? 50 : 30);
				const sway = Math.sin(now * 0.25 + f.x * 9 + (f.back ? 2 : 0)) * 3;
				const x = (f.back ? f.x - 1 / 14 : f.x) * (W + 60) - f.puff.w / 2 - 30;
				this.stamp(f.puff, (x + sway) | 0, (H - rise) | 0, cloud, f.back ? 0.16 : 0);
			}
		}
		this.ctx.putImageData(this.image, 0, 0);
	}

	dot(x, y, c) {
		const { width: W, height: H } = this.canvas;
		if (x >= 0 && y >= 0 && x < W && y < H) this.px[y * W + x] = c;
	}

	/** A disc, less another one (the crescent). */
	disc({ x: cx, y: cy, r }, c, bite) {
		for (let y = Math.ceil(cy - r); y <= cy + r; y++)
			for (let x = Math.ceil(cx - r); x <= cx + r; x++) {
				if ((x - cx) ** 2 + (y - cy) ** 2 > r * r) continue;
				if (bite && (x - bite.x) ** 2 + (y - bite.y) ** 2 < bite.r ** 2) continue;
				this.dot(x, y, c);
			}
	}

	stamp({ w, h, light }, x0, y0, shades, darker = 0) {
		const { width: W, height: H } = this.canvas;
		const last = shades.length - 1;
		const from = Math.max(0, -x0);
		const to = Math.min(w, W - x0);
		for (let y = Math.max(0, -y0); y < h && y + y0 < H; y++) {
			const Y = y + y0;
			const b = (Y & 7) << 3;
			for (let x = from; x < to; x++) {
				const v = light[y * w + x];
				if (v < 0) continue;
				const k = ((1 - v + darker) * last * 1.12 + BAYER[b | ((x + x0) & 7)] - 0.4) | 0;
				this.px[Y * W + x + x0] = shades[k < 0 ? 0 : k > last ? last : k];
			}
		}
	}
}

/** A square of dithered colour: the made-up songs' covers. */
export function cover(canvas, [a, b, c], seed) {
	const n = 24;
	canvas.width = canvas.height = n;
	const ctx = canvas.getContext("2d");
	const image = ctx.createImageData(n, n);
	const px = new Uint32Array(image.data.buffer);
	const shades = [a, b, c].map((h) => pack(hex(h)));
	const rand = random(seed);
	const angle = rand() * Math.PI * 2;
	const [cx, cy, r] = [n * (0.3 + rand() * 0.4), n * (0.3 + rand() * 0.4), 4 + rand() * 4];
	for (let y = 0; y < n; y++)
		for (let x = 0; x < n; x++) {
			const g = 0.5 + ((x - n / 2) * Math.cos(angle) + (y - n / 2) * Math.sin(angle)) / (n * 1.1);
			const inside = (x - cx) ** 2 + (y - cy) ** 2 < r * r;
			const k = ((inside ? 1.25 - g : g) * 2 + BAYER[((y & 7) << 3) | (x & 7)]) | 0;
			px[y * n + x] = shades[Math.min(2, Math.max(0, k))];
		}
	ctx.putImageData(image, 0, 0);
}

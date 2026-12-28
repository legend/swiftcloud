// The cloud with headphones. Drawn pixel by pixel; `mood` is awake, blink, sing or asleep.

const W = 38;
const H = 24;
const INK = "#1b2350";
const COLOURS = { white: "#ffffff", shade: "#cfe3fb", ink: INK, blush: "#ffb3a3", orange: "#ff5500", dark: "#c93d00" };

function paint(mood) {
	const at = new Map();
	const put = (x, y, c) => at.set(y * W + x, c);
	const ball = (x, y, cx, cy, r) => (x - cx) ** 2 + (y - cy) ** 2 < r * r;
	const M = 18.5;
	const inside = (x, y) =>
		y > 1 && y <= 21 && (ball(x, y, M, 11.5, 9.2) || ball(x, y, 7.4, 15.4, 6.6) || ball(x, y, 29.6, 15.4, 6.6) || (y > 15 && x > 7 && x < 30));
	for (let y = 0; y < H; y++)
		for (let x = 0; x < W; x++) {
			if (inside(x, y)) put(x, y, y > 19 || (y > 17 && (x < 5 || x > 32)) ? "shade" : "white");
			else if (inside(x + 1, y) || inside(x - 1, y) || inside(x, y + 1) || inside(x, y - 1)) put(x, y, "ink");
		}
	// The headphones: a band clear of the head, a cup on each side with its cushion.
	for (let y = 0; y < 11; y++)
		for (let x = 0; x < W; x++) {
			const d = Math.hypot(x - M, (y - 11.5) * 1.02);
			if (d >= 9.1 && d < 10.5) put(x, y, "orange");
			else if (d >= 10.5 && d < 11.5) put(x, y, "ink");
		}
	for (const [x0, by] of [[6, 1], [31, -1]])
		for (let y = 8; y <= 16; y++)
			for (let i = -1; i <= 4; i++) {
				const x = x0 + i * by;
				const side = i === -1 || i === 4;
				const end = y === 8 || y === 16;
				if (side && end) continue;
				if (i === 4 && (y < 10 || y > 14)) continue;
				put(x, y, side || end ? "ink" : i === 3 ? "ink" : i === 0 ? "dark" : "orange");
			}
	// The face: eyes three pixels tall, set wide.
	for (const x of [14, 22]) {
		if (mood === "asleep") for (const [a, b] of [[-1, 13], [0, 14], [1, 14], [2, 13]]) put(x + a, b, "ink");
		else if (mood === "blink") for (const a of [-1, 0, 1, 2]) put(x + a, 13, "ink");
		else for (const y of [12, 13, 14]) for (const a of [0, 1]) put(x + a, y, "ink");
	}
	for (const x of [12, 13, 24, 25]) put(x, 16, "blush");
	if (mood === "sing") {
		for (const x of [16, 17, 18, 19, 20, 21]) put(x, 15, "ink");
		for (const x of [17, 18, 19, 20]) for (const y of [16, 17]) put(x, y, "ink");
		for (const x of [18, 19]) put(x, 17, "blush");
	} else for (const [x, y] of [[17, 15], [18, 16], [19, 16], [20, 15]]) put(x, y, "ink");
	return at;
}

const moods = {};

export class Cloudling {
	constructor(canvas) {
		this.canvas = canvas;
		canvas.width = W;
		canvas.height = H;
		this.set("awake");
	}

	set(mood) {
		if (mood === this.mood) return;
		this.mood = mood;
		const ctx = this.canvas.getContext("2d");
		ctx.clearRect(0, 0, W, H);
		for (const [i, c] of (moods[mood] ??= paint(mood))) {
			ctx.fillStyle = COLOURS[c];
			ctx.fillRect(i % W, (i / W) | 0, 1, 1);
		}
	}
}

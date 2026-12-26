// An article: keys, marks, the bar that makes room, what is left to read.
"use strict";

{
	const article = $("#article");
	const text = $("#text");
	const press = s => () => $(s)?.click();
	// Escape closes a menu first.
	let busy = false;
	document.addEventListener("keydown", () => (busy = !!$("details[open], dialog[open]")), true);
	const scroll = by => scrollBy({ top: by * (innerHeight - 80), behavior: "smooth" });
	const atEnd = () => scrollY + innerHeight >= document.documentElement.scrollHeight - 4;

	// The list shows it as read when one comes back.
	const seen = (read, star) => article.dataset.doc && sessionStorage.setItem("a" + article.dataset.id, (read ? "r" : "n") + (star ? "s" : "-"));
	const star = article.dataset.star === "true";
	seen(true, star);
	addEventListener("submit", e => {
		if (e.target.action.includes("do=unread")) seen(false, star);
	});

	Object.assign(keys, {
		n: press("#after"),
		p: press("#before"),
		f: press("#full"),
		o: press("#site"),
		v: press("#site"),
		a: press("form[action*='do=star'] button, form[action*='do=unstar'] button"),
		u: press("form[action*='do=unread'] button"),
		s: press("#bar details:has(#reading) summary"),
		q: press("#bar a"),
		Escape: () => busy || $("#bar a").click(),
		j: () => scrollBy({ top: 80 }),
		k: () => scrollBy({ top: -80 }),
		" ": e => (e.shiftKey ? scroll(-1) : atEnd() ? $("#after")?.click() : scroll(1)),
		"/": () => false,
	});
	for (const by of [1, -1])
		for (const key of by > 0 ? ["+", "="] : ["-"])
			keys[key] = () => {
				const size = $("#reading [name=size]");
				if (!size) return;
				size.value = +size.value + by;
				size.dispatchEvent(new Event("input", { bubbles: true }));
			};

	const site = $("#site");
	const copy = $("#copy");
	if (copy && site) {
		copy.hidden = false;
		copy.onclick = keys.y = () => navigator.clipboard.writeText(site.href).then(() => say("Link copied"));
	}

	if (article.dataset.doc) {
		const { doc, now, color, marks, place } = article.dataset;
		const all = Marks({ root: text, doc, now: +now, color, all: JSON.parse(marks) });
		const acts = Picked(document, all);
		keys.h = acts.Highlight;
		keys.c = acts.Copy;
		// The first words that are in the window.
		const here = () => {
			const x = text.getBoundingClientRect().left + 4;
			for (let y = 70; y < innerHeight; y += 12) {
				const at = document.caretPositionFromPoint?.(x, y) || (r => r && { offsetNode: r.startContainer, offset: r.startOffset })(document.caretRangeFromPoint?.(x, y));
				if (at?.offsetNode.nodeType !== 3 || !text.contains(at.offsetNode)) continue;
				const range = document.createRange();
				range.setStart(at.offsetNode, at.offset);
				range.setEnd(at.offsetNode, Math.min(at.offsetNode.length, at.offset + 200));
				if (range.toString().trim()) return range;
			}
		};
		const add = $("#bookmark");
		const list = $("#marks");
		add.hidden = list.hidden = false;
		add.onclick = keys.b = () => (r => (r ? all.bookmark(r) : say("There is no text here.")))(here());
		const go = value => (r => r && scrollBy({ top: r.top - 90, behavior: "instant" }))(all.place(value));
		list.onclick = keys.m = () => all.list(go);

		// It goes on where reading stopped, on any device. Only who scrolls reads.
		let { at = 0, value = null } = JSON.parse(place) || {};
		let touched = false, wait = 0;
		const back = () => touched || !value || go(value);
		if (value) history.scrollRestoration = "manual";
		back();
		addEventListener("load", back);
		for (const what of ["wheel", "touchmove", "pointerdown", "keydown"])
			addEventListener(what, () => (touched = true), { passive: true, once: true });
		const keep = () => {
			if (!wait) return;
			clearTimeout(wait);
			wait = 0;
			// Nothing to go back to at the start, or once all was read. Between
			// words, as on a large picture, the last place stays.
			const room = document.documentElement.scrollHeight - innerHeight;
			const between = scrollY > 80 && scrollY < room * 0.99;
			const range = between && here();
			const now = range ? all.spot(range) : null;
			if (between && !now || now?.q === value?.q) return;
			value = now;
			at = Math.max(Date.now(), at + 1);
			const changes = [{ doc, kind: "place", id: "", at, value }];
			const body = JSON.stringify({ since: +article.dataset.now, clock: Date.now(), changes });
			fetch("/sync", { method: "POST", body, keepalive: true }).catch(() => {});
		};
		addEventListener("scroll", () => {
			if (!touched) return;
			clearTimeout(wait);
			wait = setTimeout(keep, 1500);
		}, { passive: true });
		document.addEventListener("visibilitychange", () => document.hidden && keep());
		addEventListener("pagehide", keep);
	}

	// The bar goes while one reads on and comes when one goes back.
	const bar = $("#bar");
	const left = $("#left");
	let last = scrollY;
	const told = () => {
		const room = document.documentElement.scrollHeight - innerHeight;
		const part = room > 0 ? Math.min(1, scrollY / room) : 1;
		const minutes = Math.ceil((left.dataset.words / 230) * (1 - part));
		left.textContent = `${minutes ? minutes + " min left · " : ""}${Math.round(part * 100)}%`;
		if (Math.abs(scrollY - last) > 8) bar.classList.toggle("away", scrollY > last && scrollY > 80), (last = scrollY);
	};
	addEventListener("scroll", told, { passive: true });
	addEventListener("load", told);
	document.body.addEventListener("look", told);
	told();
}

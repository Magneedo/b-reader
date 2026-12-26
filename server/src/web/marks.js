// Bookmarks, highlights and notes in a text. They go to all devices of the
// account through /sync.
"use strict";

/// `root`: what is read. `doc`: its name for /sync. `all`: the marks so far.
/// `now`: the counter of the server when it told them. `more`: what each mark
/// also says about its place, like the chapter.
function Marks({ root, doc, all, now, color, more = {} }) {
	const page = root.ownerDocument;
	let marks = new Map(all.map(m => [m.id, m]));

	/// The letters without spaces, and where each one is. Programs disagree
	/// about spaces, never about letters.
	const letters = () => {
		const walk = page.createTreeWalker(root, NodeFilter.SHOW_TEXT);
		const nodes = [];
		let text = "";
		for (let node; (node = walk.nextNode()); ) {
			const data = node.data;
			for (let i = 0; i < data.length; i++) {
				if (/\s/.test(data[i])) continue;
				text += data[i];
				nodes.push(node, i);
			}
		}
		return { text, nodes };
	};
	const bare = s => s.replace(/\s+/g, "");

	/// Where a mark's words are, nearest to where they were.
	const find = ({ text }, mark) => {
		const words = bare(mark.text || mark.q || "");
		const near = (mark.f || 0) * text.length;
		let best = -1;
		for (let at = words ? text.indexOf(words) : -1; at >= 0; at = text.indexOf(words, at + 1))
			if (best < 0 || Math.abs(at - near) < Math.abs(best - near)) best = at;
		return best >= 0 ? [best, best + words.length] : null;
	};

	const paint = () => {
		for (const old of root.querySelectorAll("mark[data-mark]")) {
			const parent = old.parentNode;
			old.replaceWith(...old.childNodes);
			parent.normalize();
		}
		for (const { id, value } of marks.values()) {
			if (value.type !== "highlight") continue;
			const all = letters();
			const place = find(all, value);
			if (!place) continue;
			// Each piece of text gets its own element, the last one first.
			let to = place[1] - 1;
			while (to >= place[0]) {
				const node = all.nodes[2 * to];
				let from = to;
				while (from > place[0] && all.nodes[2 * (from - 1)] === node) from--;
				const range = page.createRange();
				range.setStart(node, all.nodes[2 * from + 1]);
				range.setEnd(node, all.nodes[2 * to + 1] + 1);
				const mark = page.createElement("mark");
				mark.className = value.color || "blue";
				if (value.note) mark.classList.add("noted"), (mark.title = value.note);
				mark.dataset.mark = id;
				range.surroundContents(mark);
				to = from - 1;
			}
		}
	};

	/// Keeps a mark, or with null forgets it, here and on the server.
	const keep = async (id, value) => {
		const old = marks.get(id);
		const at = Math.max(Date.now(), (old?.at || 0) + 1);
		const change = { doc, kind: "mark", id, at, value };
		if (value) marks.set(id, change);
		else marks.delete(id);
		paint();
		try {
			const body = JSON.stringify({ since: now, clock: Date.now(), changes: [change] });
			const answer = await fetch("/sync", { method: "POST", body });
			if (!answer.ok) throw answer.status;
			const news = await answer.json();
			if (news.refused) throw "refused";
			now = news.now;
			// What other devices did meanwhile comes along.
			for (const one of news.changes) {
				if (one.doc !== doc || one.kind !== "mark") continue;
				if (one.value) marks.set(one.id, one);
				else marks.delete(one.id);
			}
		} catch {
			if (old) marks.set(id, old);
			else marks.delete(id);
			say("Not kept: the server does not answer.");
		}
		paint();
	};
	const name = () => [...crypto.getRandomValues(new Uint8Array(16))].map(b => b.toString(16).padStart(2, "0")).join("");

	/// The words between two points of the text as a mark.
	const words = range => {
		const { text, nodes } = letters();
		let from = -1, to = -1;
		for (let i = 0; i < nodes.length; i += 2) {
			if (!range.isPointInRange(nodes[i], nodes[i + 1]) || !range.isPointInRange(nodes[i], nodes[i + 1] + 1)) continue;
			if (from < 0) from = i / 2;
			to = i / 2;
		}
		if (from < 0) return null;
		const place = { ...more, f: from / text.length, q: text.slice(from, from + 64) };
		return { ...place, text: range.toString().replace(/\s+/g, " ").trim().slice(0, 8000) };
	};

	/// Where a range starts, as every device finds it again.
	const spot = range => {
		const { text, nodes } = letters();
		let from = 0, to = text.length;
		while (from < to) {
			const at = (from + to) >> 1;
			if (range.comparePoint(nodes[2 * at], nodes[2 * at + 1]) < 0) from = at + 1;
			else to = at;
		}
		return from < text.length ? { c: 0, ...more, f: from / text.length, q: text.slice(from, from + 64), by: "web" } : null;
	};

	/// Asks for a note.
	const write = (value, done) => {
		const box = make("textarea", "", { value: value.note || "", rows: 5 });
		const save = make("button", "Save", { className: "main" });
		const no = make("button", "Cancel", { className: "plain" });
		const ends = make("div", "", { className: "ends" });
		ends.append(no, save);
		const dialog = show(make("h2", "Note"), box, ends);
		no.onclick = () => dialog.close();
		save.onclick = () => (dialog.close(), done({ ...value, note: box.value.trim() }));
		box.focus();
	};

	const highlight = (range, note) => {
		const value = range && words(range);
		if (!value) return;
		const mark = { ...value, type: "highlight", color, note: "" };
		if (note) write(mark, value => keep(name(), value));
		else keep(name(), mark);
	};

	/// What can be done with a highlight.
	const edit = id => {
		const mark = marks.get(id);
		if (!mark) return;
		const colors = make("div", "", { className: "colors" });
		const box = show(make("h2", "Highlight"), colors);
		for (const c of ["blue", "yellow", "green", "pink"]) {
			const b = make("button", "", { className: c, ariaLabel: c });
			b.setAttribute("aria-pressed", (mark.value.color || "blue") === c);
			b.onclick = () => {
				box.close();
				color = c;
				fetch("/reading", { method: "POST", body: new URLSearchParams({ color: c }) }).catch(() => {});
				keep(id, { ...mark.value, color: c });
			};
			colors.append(b);
		}
		const row = make("div", "", { className: "row" });
		const add = (words, act) => {
			const b = make("button", words);
			b.onclick = () => (box.close(), act());
			row.append(b);
		};
		add(mark.value.note ? "Edit the note" : "Add a note", () => write(mark.value, value => keep(id, value)));
		add("Copy", () => navigator.clipboard.writeText(mark.value.text).then(() => say("Copied")));
		add("Remove highlight", () => keep(id, null));
		if (mark.value.note) $("div", box).append(make("p", mark.value.note, { className: "wrap" }));
		$("div", box).append(row);
	};
	root.addEventListener("click", e => {
		const mark = e.target.closest("mark[data-mark]");
		if (mark && page.getSelection().isCollapsed && !e.target.closest("a")) edit(mark.dataset.mark);
	});

	/// The rectangle of a mark's first letter.
	const place = value => {
		const all = letters();
		const at = find(all, value)?.[0] ?? Math.floor((value.f || 0) * (all.text.length - 1));
		if (!all.nodes[2 * at]) return null;
		const range = page.createRange();
		range.setStart(all.nodes[2 * at], all.nodes[2 * at + 1]);
		range.setEnd(all.nodes[2 * at], all.nodes[2 * at + 1] + 1);
		return range.getBoundingClientRect();
	};

	/// Everything marked, in the order of the text. `go` leads to a mark.
	const list = go => {
		const ul = make("ul", "", { className: "found" });
		const order = [...marks.values()].sort((a, b) => (a.value.c || 0) - (b.value.c || 0) || (a.value.f || 0) - (b.value.f || 0));
		const box = show(make("h2", "Highlights and bookmarks"), order.length ? ul : make("p", "No bookmarks or highlights yet.", { className: "dim" }));
		for (const { id, value } of order) {
			const li = make("li", "");
			const to = make("button", "");
			const dot = make("i", "", { className: value.type === "bookmark" ? "bookmark" : value.color });
			to.append(dot, (value.text || value.q?.trim() || "Bookmark").slice(0, 120));
			if (value.note) to.append(make("small", value.note.slice(0, 120)));
			to.onclick = () => (box.close(), go(value));
			const away = make("button", "Delete", { className: "plain" });
			away.onclick = () => (keep(id, null), li.remove());
			li.append(to, away);
			ul.append(li);
		}
	};

	/// Remembers this place, or forgets it when it is remembered already.
	const bookmark = range => {
		const value = words(range);
		if (!value) return;
		const near = [...marks.values()].find(m => m.value.type === "bookmark" && (m.value.c ?? 0) === (more.c ?? 0) && Math.abs(m.value.f - value.f) < 0.002);
		keep(near ? near.id : name(), near ? null : { ...value, text: value.text.slice(0, 200), type: "bookmark" });
		say(near ? "Bookmark removed" : "Bookmarked");
	};

	paint();
	return { highlight, bookmark, list, place, spot, edit };
}

/// A bar for what is selected in `page`, with the app's buttons.
function Picked(page, marks) {
	let bar = null;
	const range = () => {
		const s = page.getSelection();
		return s.rangeCount && !s.isCollapsed && s.toString().trim() ? s.getRangeAt(0) : null;
	};
	const away = () => (bar?.remove(), (bar = null));
	const done = act => () => {
		const r = range();
		if (r) act(r);
		page.getSelection().removeAllRanges();
		away();
	};
	const acts = {
		Highlight: done(r => marks.highlight(r)),
		Note: done(r => marks.highlight(r, true)),
		Copy: done(r => navigator.clipboard.writeText(r.toString()).then(() => say("Copied"))),
		"Look up": done(r => open("https://en.wikipedia.org/wiki/Special:Search?search=" + encodeURIComponent(r.toString().trim().slice(0, 200)), "_blank", "noopener")),
		Cancel: done(() => {}),
	};
	let wait = 0;
	page.addEventListener("selectionchange", () => {
		clearTimeout(wait);
		wait = setTimeout(() => {
			if (!range()) return away();
			if (bar) return;
			bar = make("div", "", { id: "picked" });
			for (const [words, act] of Object.entries(acts)) {
				const b = make("button", words, { ariaLabel: words });
				const icon = $("#icon-" + words.replace(" up", "up"));
				if (icon) b.prepend(icon.content.cloneNode(true));
				// The selection must outlive the press.
				b.addEventListener("pointerdown", e => e.preventDefault());
				b.onclick = act;
				bar.append(b);
			}
			document.body.append(bar);
		}, 250);
	});
	return acts;
}

// The settings act at once: the form's values become the page's look.
{
	const form = $("#reading");
	let wait = 0;
	form?.addEventListener("input", () => {
		const f = new FormData(form);
		const body = document.body;
		for (const r of form.querySelectorAll("input[type=range]")) r.nextElementSibling.textContent = r.value;
		for (const name of ["theme", "font"]) for (const r of form.querySelectorAll(`[name=${name}]`)) body.classList.toggle(r.value, r.checked);
		body.classList.toggle("justify", f.get("justify") === "true");
		for (const [name, as, unit] of [["size", "--size", "px"], ["line", "--line-height", ""], ["margin", "--margin", "px"]])
			body.style.setProperty(as, f.get(name) + unit);
		body.dispatchEvent(new Event("look"));
		clearTimeout(wait);
		wait = setTimeout(() => fetch("/reading", { method: "POST", body: new URLSearchParams(f) }).catch(() => say("Not kept: the server does not answer.")), 400);
	});
}

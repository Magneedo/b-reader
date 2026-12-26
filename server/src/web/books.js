// Books. Everything works without this, a little less comfortably.
"use strict";

// Arrows go from cover to cover, x shows one's details.
{
	const tiles = [...document.querySelectorAll(".books a:first-child")];
	const go = by => () => {
		const at = tiles.indexOf(document.activeElement);
		tiles[at < 0 ? 0 : Math.max(0, Math.min(at + by, tiles.length - 1))].focus();
	};
	// The one below or above, also in another row of books.
	const row = by => () => {
		const at = document.activeElement.getBoundingClientRect();
		if (!tiles.includes(document.activeElement)) return go(0)();
		const far = t => {
			const box = t.getBoundingClientRect(), down = (box.top - at.top) * by;
			return down > 1 ? down * 9 + Math.abs(box.left - at.left) : Infinity;
		};
		const next = tiles.reduce((a, b) => (far(b) < far(a) ? b : a));
		if (far(next) < Infinity) next.focus();
	};
	if (tiles.length) Object.assign(keys, { ArrowRight: go(1), ArrowLeft: go(-1), ArrowDown: row(1), ArrowUp: row(-1) });
	const details = tile => tile?.parentNode.querySelector(".icon");
	keys.x = () => details(document.activeElement)?.click();
	keys.s = () => $(".top .segments a:not([aria-current])")?.click();
	document.addEventListener("contextmenu", e => {
		const more = details(e.target.closest(".books a:first-child"));
		if (more && !e.shiftKey) e.preventDefault(), more.click();
	});
}

// Everything on the page at once, and names that contain what is typed.
document.addEventListener("input", e => {
	const { all, find } = e.target.dataset;
	if (all !== undefined) document.querySelectorAll("input[name=book]").forEach(b => (b.checked = e.target.checked));
	if (find !== undefined) {
		const term = e.target.value.trim().toLowerCase();
		for (const li of document.querySelectorAll(".names li")) li.hidden = !li.textContent.toLowerCase().includes(term);
	}
});

// Names to choose from while typing: <input data-names="tags" data-many>.
document.addEventListener("input", async e => {
	const field = e.target, kind = field.dataset && field.dataset.names;
	if (!kind) return;
	const many = field.dataset.many !== undefined, mark = kind === "authors" ? "&" : ",";
	const cut = many ? field.value.lastIndexOf(mark) + 1 : 0;
	const before = field.value.slice(0, cut), term = field.value.slice(cut).trim();
	let list = field.list;
	if (!list) {
		list = document.createElement("datalist");
		list.id = "names-" + document.querySelectorAll("datalist").length;
		field.after(list);
		field.setAttribute("list", list.id);
		field.autocomplete = "off";
	}
	if (!term || field.asked === term) return;
	field.asked = term;
	const answer = await fetch(`/library/names/${kind}?q=${encodeURIComponent(term)}`);
	if (!answer.ok || field.asked !== term) return;
	list.replaceChildren(...(await answer.json()).map(n => new Option("", before + (before && " ") + n.name)));
});

// Shelves in order by dragging.
for (const list of document.querySelectorAll(".order")) {
	let moved = null;
	for (const row of list.children) row.draggable = true;
	list.addEventListener("dragstart", e => { moved = e.target.closest("li"); });
	list.addEventListener("dragover", e => {
		const row = e.target.closest("li");
		if (!moved || !row || row === moved) return;
		e.preventDefault();
		const box = row.getBoundingClientRect();
		row[e.clientY < box.top + box.height / 2 ? "before" : "after"](moved);
	});
	list.addEventListener("dragend", () => {
		moved = null;
		[...list.children].forEach((row, n) => { row.querySelector("input[type=number]").value = n + 1; });
	});
}

// Descriptions as they will look, with bold words and lists.
for (const look of document.querySelectorAll(".rich")) {
	const label = look.previousElementSibling, plain = label.querySelector("textarea");
	const tools = document.createElement("div");
	tools.className = "tools";
	for (const [words, what] of [["Bold", "bold"], ["Italic", "italic"], ["List", "insertUnorderedList"], ["No style", "removeFormat"]]) {
		const button = document.createElement("button");
		button.type = "button";
		button.className = "plain";
		button.textContent = words;
		// The selected words stay selected.
		button.addEventListener("mousedown", e => e.preventDefault());
		button.addEventListener("click", () => { look.focus(); document.execCommand(what); });
		tools.append(button);
	}
	look.before(tools);
	look.contentEditable = "true";
	look.setAttribute("role", "textbox");
	look.setAttribute("aria-multiline", "true");
	look.setAttribute("aria-label", label.querySelector("span").textContent);
	label.addEventListener("click", () => look.focus());
	look.addEventListener("input", () => { plain.value = look.innerHTML; });
	plain.hidden = true;
	look.hidden = false;
}

// How far an upload is, and files dropped on the page.
for (const form of document.querySelectorAll("form[data-upload]")) {
	const field = form.querySelector("input[type=file]"), bar = form.querySelector("progress");
	form.addEventListener("submit", e => {
		e.preventDefault();
		const call = new XMLHttpRequest(), button = form.querySelector("button");
		const failed = () => {
			button.disabled = false;
			bar.hidden = true;
			say(call.status === 413 ? "That is too large." : "The upload did not work. Try again.");
		};
		call.open("POST", form.getAttribute("action") || location.pathname);
		call.setRequestHeader("X-Requested-With", "XMLHttpRequest");
		call.upload.onprogress = e => { if (e.lengthComputable) bar.value = e.loaded / e.total; };
		call.onload = () => call.status === 200 ? location.assign(JSON.parse(call.response).location) : failed();
		call.onerror = failed;
		bar.hidden = false;
		button.disabled = true;
		call.send(new FormData(form));
	});
	if (form.classList.contains("drop")) {
		addEventListener("dragover", e => e.preventDefault());
		addEventListener("drop", e => {
			e.preventDefault();
			if (!e.dataTransfer.files.length) return;
			field.files = e.dataTransfer.files;
			form.requestSubmit();
		});
	}
}

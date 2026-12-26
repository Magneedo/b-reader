// Keys, menus and questions for all pages. They work without it.
"use strict";

const $ = (s, from = document) => from.querySelector(s);
const typing = e => /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName) || e.target.isContentEditable;

/// Says something at the bottom of the window.
function say(text) {
	const p = document.createElement("p");
	p.textContent = text;
	$("#toast").replaceChildren(p);
}

/// Shows a dialog with this inside; it is gone once closed.
function show(...inside) {
	const box = document.createElement("dialog");
	const div = document.createElement("div");
	div.append(...inside);
	box.append(div);
	box.addEventListener("click", e => e.target === box && box.close());
	box.addEventListener("close", () => box.remove());
	document.body.append(box);
	box.showModal();
	return box;
}

function make(tag, text, more) {
	return Object.assign(document.createElement(tag), { textContent: text }, more);
}

// Questions before something is lost: <form data-ask="Delete it?">
document.addEventListener("submit", e => {
	const from = e.submitter?.dataset.ask ? e.submitter : e.target;
	if (!from.dataset.ask || from.dataset.sure) return;
	e.preventDefault();
	const yes = make("button", e.submitter?.textContent || "Yes", { className: "main" });
	const no = make("button", "Cancel", { className: "plain" });
	const ends = make("div", "", { className: "ends" });
	ends.append(no, yes);
	const box = show(make("p", from.dataset.ask), ends);
	no.onclick = () => box.close();
	yes.onclick = () => {
		box.close();
		from.dataset.sure = 1;
		e.target.requestSubmit(e.submitter);
		delete from.dataset.sure;
	};
	yes.focus();
});

// Passwords can be looked at while they are typed.
document.querySelectorAll("button.show").forEach(button => {
	const field = $("input", button.parentElement);
	button.hidden = false;
	button.onclick = () => {
		const shown = field.type === "password";
		field.type = shown ? "text" : "password";
		button.setAttribute("aria-pressed", shown);
		button.title = shown ? "Hide the password" : "Show the password";
		button.setAttribute("aria-label", button.title);
	};
	// It is a password again when it is sent, so the browser keeps it as one.
	field.form?.addEventListener("submit", () => (field.type = "password"));
});

// Fields that act at once: <select data-now>
document.addEventListener("change", e => e.target.dataset.now !== undefined && e.target.form.requestSubmit());

// One menu at a time, closed by a click elsewhere or Escape.
const menus = but => document.querySelectorAll("details.menu[open]").forEach(m => m.contains(but) || (m.open = false));
document.addEventListener("click", e => menus(e.target));

// Pages may add keys of their own: keys.x = () => …
const keys = {
	"?": () => {
		const all = make("dl", "");
		const add = (key, what) => all.append(make("dt", key), make("dd", what));
		add("1  2  3  4", "The pages, in the order of the menu");
		add("/", "Search this page");
		add("Esc", "Leave the search field");
		all.append(...($("#keys")?.cloneNode(true).children || []));
		const close = make("button", "Close", { className: "main" });
		const ends = make("div", "", { className: "ends" });
		ends.append(close);
		const box = show(make("h2", "Keyboard shortcuts"), all, ends);
		close.onclick = () => box.close();
	},
	"/": () => {
		const field = $("main input[type=search]");
		if (field) field.focus(), field.select();
		else location.href = "/search";
	},
};
document.querySelectorAll(".rail a").forEach((a, i) => (keys[i + 1] = () => a.click()));
document.addEventListener("keydown", e => {
	if (e.key === "Escape") {
		menus();
		if (typing(e)) e.target.blur();
	}
	if (e.ctrlKey || e.altKey || e.metaKey || typing(e) || $("dialog[open]")) return;
	const act = keys[e.key];
	if (act && act(e) !== false) e.preventDefault();
});

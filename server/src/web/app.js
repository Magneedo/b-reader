// What all apps share. Pages work without it.
"use strict";

// Questions before something is lost: <form data-ask="Delete it?">
document.addEventListener("submit", e => {
	const ask = (e.submitter && e.submitter.dataset.ask) || e.target.dataset.ask;
	if (ask && !confirm(ask)) e.preventDefault();
});

// Fields that act at once: <select data-now>
document.addEventListener("change", e => {
	if (e.target.dataset.now !== undefined) e.target.form.requestSubmit();
});

// One menu at a time, closed by a click elsewhere or Escape.
document.addEventListener("click", e => {
	for (const menu of document.querySelectorAll("details.menu[open]"))
		if (!menu.contains(e.target)) menu.open = false;
});
document.addEventListener("keydown", e => {
	if (e.key === "Escape")
		for (const menu of document.querySelectorAll("details.menu[open]")) menu.open = false;
	if (e.key === "/" && !/^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName) && !e.target.isContentEditable) {
		const field = document.querySelector(".bar input[type=search], input[type=search]");
		if (field) {
			e.preventDefault();
			field.select();
		}
	}
});

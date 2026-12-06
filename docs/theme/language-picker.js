// Adds a language menu next to the theme picker. The English book is served
// at the site root and each translation in a subdirectory named after its
// language, with the same page paths, so switching keeps you on the same page.
(function () {
    "use strict";

    const languages = [
        { code: "en", name: "English" },
        { code: "ru", name: "Русский" },
    ];
    const current = document.documentElement.lang || "en";

    // mdBook sets path_to_root on every page: "", "../", "../../" ... and an
    // empty one would resolve to the page itself rather than its directory
    const root = new URL((typeof path_to_root === "string" && path_to_root) || "./", location.href);
    const page = location.href.slice(root.href.length);
    let site = root.href;
    if (current !== "en" && site.endsWith(current + "/")) {
        site = site.slice(0, -(current.length + 1));
    }

    const bar = document.querySelector(".left-buttons");
    if (!bar) {
        return;
    }

    const toggle = document.createElement("button");
    toggle.id = "language-toggle";
    toggle.className = "icon-button";
    toggle.type = "button";
    toggle.title = "Change language";
    toggle.setAttribute("aria-label", "Change language");
    toggle.setAttribute("aria-haspopup", "true");
    toggle.setAttribute("aria-expanded", "false");
    toggle.textContent = current.toUpperCase();

    const list = document.createElement("ul");
    list.id = "language-list";
    list.className = "theme-popup";
    list.setAttribute("role", "menu");

    for (const language of languages) {
        const item = document.createElement("li");
        item.setAttribute("role", "none");
        const link = document.createElement("a");
        link.setAttribute("role", "menuitem");
        link.className = "theme";
        link.textContent = language.name;
        link.lang = language.code;
        link.href = site + (language.code === "en" ? "" : language.code + "/") + page;
        if (language.code === current) {
            link.setAttribute("aria-current", "true");
            link.classList.add("theme-selected");
        }
        item.appendChild(link);
        list.appendChild(item);
    }

    const wrapper = document.createElement("div");
    wrapper.id = "language-picker";
    wrapper.appendChild(toggle);
    wrapper.appendChild(list);
    bar.appendChild(wrapper);

    // mdBook's .theme-popup is display: none, so `hidden` alone can't show it
    let open = false;
    function show(want) {
        open = want;
        list.style.display = want ? "block" : "none";
        toggle.setAttribute("aria-expanded", String(want));
    }

    toggle.addEventListener("click", (event) => {
        event.stopPropagation();
        show(!open);
    });
    document.addEventListener("click", () => show(false));
    document.addEventListener("keydown", (event) => {
        if (event.key === "Escape") {
            show(false);
        }
    });
})();

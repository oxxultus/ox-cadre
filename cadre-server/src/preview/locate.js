// oxlint-disable-next-line no-unused-expressions -- Rust passes this function expression to the page with serialized arguments.
(args) => {
  const visible = (el) =>
    el && el.getClientRects().length && getComputedStyle(el).visibility !== "hidden";
  function locate(query) {
    if (typeof query === "string") return document.querySelector(query);
    if (!query) return null;
    if (query.selector || query.css) return document.querySelector(query.selector || query.css);
    const matches = Array.from(document.querySelectorAll("body *"))
      .filter(visible)
      .filter((element) => {
        const label =
          element.getAttribute("aria-label") ||
          element.labels?.[0]?.innerText ||
          element.innerText ||
          element.placeholder ||
          "";
        const role =
          element.getAttribute("role") ||
          {
            BUTTON: "button",
            A: "link",
            INPUT: "textbox",
            TEXTAREA: "textbox",
            SELECT: "combobox",
          }[element.tagName];
        const name = query.name ?? query.text ?? query.label ?? query.value;
        return (
          (query.role || name) &&
          (!query.role || role === query.role) &&
          (!name || (query.exact ? label.trim() === name : label.includes(name)))
        );
      });
    return matches[query.index ?? matches.length - 1];
  }
  const el = locate(args.selector || args.locator || args.source);
  if (!args.action) {
    if (
      args.ready &&
      (document.readyState === "loading" ||
        (args.ready === "load" && document.readyState !== "complete"))
    )
      return null;
    if ((args.selector || args.locator) && !visible(el)) return null;
    if (args.text && !document.body?.innerText.includes(args.text)) return null;
    if (args.urlIncludes && !location.href.includes(args.urlIncludes)) return null;
    return {
      url: location.href,
      title: document.title,
      loading: document.readyState !== "complete",
    };
  }
  if (args.action === "scroll") {
    if (!el && (args.selector || args.locator)) return null;
    (el || window).scrollBy(args.deltaX || 0, args.deltaY || 0);
    return {};
  }
  const target =
    el ||
    (!args.selector && !args.locator && args.action === "type" ? document.activeElement : null);
  if (!visible(target)) return null;
  target.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
  if (args.action === "type") {
    target.focus();
    if (args.clear !== false) target.select?.();
    return {};
  }
  if (args.action === "select" && target.options && Array.isArray(args.values)) {
    for (const option of target.options) option.selected = args.values.includes(option.value);
    for (const name of ["input", "change"])
      target.dispatchEvent(new Event(name, { bubbles: true }));
    return { selected: Array.from(target.selectedOptions, (o) => o.value) };
  }
  const point = (e) => {
    const rect = e.getBoundingClientRect();
    return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 };
  };
  if (args.action === "drag") {
    const end = locate(args.target);
    return visible(end) ? { ...point(target), end: point(end) } : null;
  }
  return ["click", "hover"].includes(args.action) ? point(target) : null;
};

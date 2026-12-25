(() => {
  const selector = (element) => {
    const path = [];
    for (let el = element; el; el = el.parentElement) {
      if (el.id) {
        path.unshift("#" + CSS.escape(el.id));
        break;
      }
      if (!el.parentElement) break;
      path.unshift(
        el.localName +
          ":nth-child(" +
          (Array.prototype.indexOf.call(el.parentElement.children, el) + 1) +
          ")",
      );
    }
    return path.join(" > ");
  };
  const controls = Array.from(
    document.querySelectorAll("a[href],button,input,select,textarea,[role],[contenteditable]"),
  )
    .filter((el) => el.getClientRects().length && getComputedStyle(el).visibility !== "hidden")
    .slice(0, 120)
    .map((el) => ({
      selector: selector(el),
      role: el.getAttribute("role") || el.localName,
      name: (
        el.getAttribute("aria-label") ||
        el.labels?.[0]?.innerText ||
        el.innerText ||
        el.placeholder ||
        ""
      )
        .trim()
        .slice(0, 180),
    }));
  return {
    url: location.href,
    title: document.title,
    loading: document.readyState !== "complete",
    visibleText: (document.body?.innerText || "").slice(0, 24000),
    accessibilityTree: controls,
  };
})();

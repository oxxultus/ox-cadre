// Headless Chromium doesn't paint native select popups into screencast frames.
// This script runs in an isolated world, with no access to the host application.
(() => {
  let target;
  addEventListener(
    "mousedown",
    (event) => {
      if (!event.isTrusted || event.button !== 0) return;
      const select = event.composedPath()[0];
      if (
        !(select instanceof HTMLSelectElement) ||
        select.matches(":disabled") ||
        select.multiple ||
        select.size > 1 ||
        !select.length ||
        select.length > 2000
      )
        return;
      event.preventDefault();
      select.focus();
      target = select;
      const { x, y, width, height } = select.getBoundingClientRect();
      const options = Array.from(select.options, (option) => ({
        label: option.label.slice(0, 256),
        disabled: option.matches(":disabled"),
      }));
      reportSelect(
        JSON.stringify({ x, y, width, height, options, selectedIndex: select.selectedIndex }),
      );
    },
    true,
  );
  globalThis.chooseIndex = (index) => {
    const select = target;
    target = null;
    if (
      !select?.isConnected ||
      select.matches(":disabled") ||
      select.selectedIndex === index ||
      !select.options[index] ||
      select.options[index].matches(":disabled")
    )
      return;
    select.selectedIndex = index;
    select.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };
})();

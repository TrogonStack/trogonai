// The standalone walkthrough mounts this same controller without a Vue runtime.
export function mountJourneyPlayback(root: HTMLElement) {
  const control = root.querySelector<HTMLButtonElement>("button[data-motion-controls]")!;
  const reduce = matchMedia("(prefers-reduced-motion: reduce)");
  const staticMode = new URLSearchParams(location.search).get("motion") === "static"
    || document.documentElement.dataset.motion === "static";
  let paused = false;

  function render() {
    root.dataset.motionState = staticMode ? "static" : reduce.matches ? "reduced"
      : paused ? "paused" : "playing";
    control.hidden = staticMode || reduce.matches;
    control.title = paused ? "Resume animation" : "Pause animation";
    control.setAttribute("aria-label", control.title);
  }

  function toggle() {
    paused = !paused;
    render();
  }

  control.addEventListener("click", toggle);
  reduce.addEventListener("change", render);
  render();
  return () => {
    control.removeEventListener("click", toggle);
    reduce.removeEventListener("change", render);
  };
}

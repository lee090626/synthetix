// Local development uses polling instead of a WebSocket so the dev server stays dependency-free.
// A page may define `__showBuildError(error)` first (the build error page does);
// otherwise the build error goes to the runtime's error overlay.
const __onBuildError = typeof __showBuildError === 'function'
  ? __showBuildError
  : (error) => {
    // Application errors stay underneath and return once the build error clears.
    if (error !== __buildError) {
      __buildError = error;
      renderErrorOverlay();
    }
  };
let __devVersion = null;
setInterval(async () => {
  try {
    const response = await fetch('/__synthetix/status', { cache: 'no-store' });
    if (!response.ok) return;
    const { version, error } = await response.json();
    if (__devVersion === null) __devVersion = version;
    else if (version !== __devVersion) location.reload();
    __onBuildError(error ?? null);
  } catch (_) {}
}, 500);

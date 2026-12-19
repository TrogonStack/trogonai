// Only the local Vite dev server provides the loopback listener check.
export const localConsole =
  import.meta.env.DEV && ['127.0.0.1', 'localhost', '[::1]'].includes(window.location.hostname);

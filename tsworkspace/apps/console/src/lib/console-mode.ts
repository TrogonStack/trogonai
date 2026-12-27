// Sample data stays where nothing real is at stake: the Vite dev server and the local OAuth demo,
// whose server marks the page. Other builds serve only areas backed by a real service.
export const sampleData =
  import.meta.env.DEV ||
  document.head.querySelector('meta[name="trogonai-local-oauth"][content="openrouter"]') !== null;

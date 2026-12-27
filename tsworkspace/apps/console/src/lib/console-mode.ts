// Sample data stays where nothing real is at stake: the Vite dev server and the local OAuth demo,
// whose server marks the page. Any other build serves the areas backed by a real service, which
// today is the Board alone, so an operator never mistakes fake records for theirs.
export const sampleData =
  import.meta.env.DEV ||
  document.head.querySelector('meta[name="trogonai-local-oauth"][content="openrouter"]') !== null;

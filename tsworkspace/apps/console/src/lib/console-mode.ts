// Sample data stays where nothing real is at stake: the Vite dev server and the local OAuth demo,
// whose server marks the page. Other builds serve only areas backed by a real service.
export const sampleData =
  import.meta.env.DEV ||
  document.head.querySelector('meta[name="trogonai-local-oauth"][content="openrouter"]') !== null;

/** Whether the server that sent this page also relays to the scheduler. Only that server marks the page. */
export const hostsScheduler = () =>
  document.head.querySelector('meta[name="trogonai-scheduler"][content="service"]') !== null;

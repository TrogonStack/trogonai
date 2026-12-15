export function nodeCommand(args, environment = process.env) {
  const patch = environment.JS_BINARY__NODE_PATCHES;
  return {
    executable: environment.JS_BINARY__NODE_BINARY ?? process.execPath,
    args: patch ? ['--require', patch, ...args] : args,
  };
}

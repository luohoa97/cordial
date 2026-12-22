// Writes 256 MiB to stdout with no newline, then stays alive. A plugin with
// no capabilities at all can do this; the host must not buffer it whole.
await Deno.stdout.write(new Uint8Array(256 * 1024 * 1024).fill(0x61));
setInterval(() => {}, 1000);

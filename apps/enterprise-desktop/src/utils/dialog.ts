/**
 * Cross-environment confirmation helper.
 *
 * In Tauri v2 with `tauri-plugin-dialog`, `window.confirm` is patched to an
 * `async` function returning `Promise<boolean>`. Calling it synchronously
 * (`!window.confirm(...)`) evaluates `!Promise` to `false` immediately.
 * Always await this helper so both Tauri's async dialog and standard browser
 * synchronous `window.confirm` behave consistently.
 */
export async function confirmAction(message: string): Promise<boolean> {
  return Boolean(await Promise.resolve(window.confirm(message)));
}

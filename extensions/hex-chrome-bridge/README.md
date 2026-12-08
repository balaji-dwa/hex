# Hex Chrome bridge

Hex Annotate on macOS uses this extension to capture the active Chrome page and identify elements under annotation strokes. Chrome launches Hex as a Native Messaging host, which connects to the running Slippy service through an owner-only Unix socket.

The extension acts on the top document of HTTP and HTTPS tabs, including background tabs. Restrict the extension's site access in Chrome if you want to grant fewer sites. Replacement requires a current selection receipt from the same document and editable control. Chrome exposes selection offsets for text, search, URL, and telephone inputs, plus textareas and contenteditable fields.

## Load it locally

1. Open `chrome://extensions` and enable **Developer mode**.
2. Select **Load unpacked** and choose this directory.
3. Copy the extension ID from Chrome's extension details.
4. Create `com.anomaly.hex.chrome_bridge.json` in `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/`. Replace the path with the absolute path to your Hex executable and replace `EXTENSION_ID` with the ID from Chrome.

   ```json
   {
     "name": "com.anomaly.hex.chrome_bridge",
     "description": "Hex Chrome bridge",
     "path": "/Applications/Hex.app/Contents/MacOS/hex",
     "type": "stdio",
     "allowed_origins": ["chrome-extension://EXTENSION_ID/"]
   }
   ```

5. Start Hex and sign in to Slippy. Reload an allowed web tab after registering the host or signing in.

Chrome can launch the executable directly from the manifest. For manual tests, the same executable accepts `hex chrome-host` and uses `chrome-bridge/host.sock` under Hex's application support directory. For an isolated run, set `HEX_CHROME_BRIDGE_SOCKET` or pass `--socket` to that command.

## Deploy it through managed Chrome

1. Publish the extension through your organization's approved Chrome distribution channel and use its published ID.
2. Install the same host manifest under `/Library/Google/Chrome/NativeMessagingHosts/` with the managed Hex executable path and published ID.
3. Set the extension ID and update URL in `ExtensionInstallForcelist` or `ExtensionSettings`. If your configuration restricts native hosts, allow `com.anomaly.hex.chrome_bridge` in `NativeMessagingAllowlist`.

## Verify against Chrome for Testing

Build Hex with `cargo build --locked --bin hex`. Run the fixture with the absolute paths to the browser and that binary. The fixture uses a temporary Chrome profile and a loopback page.

```sh
node extensions/hex-chrome-bridge/verify.mjs "/path/to/Google Chrome for Testing" target/debug/hex
FORCE_FALLBACK=1 node extensions/hex-chrome-bridge/verify.mjs "/path/to/Google Chrome for Testing" target/debug/hex
```

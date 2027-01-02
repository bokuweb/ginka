# gpui-cef

Source from https://github.com/bokuweb/gpui-cef at 1e8870069d8765d7aeb6cc74f1026bd7bca4aed2
(v0.1.1, MIT OR Apache-2.0). The manifest resolves the original workspace fields
locally. On macOS, the patch exposes the view host and viewport size, filters
subframe address changes and lets a workspace use a distinct request context.
Creation is asynchronous so CEF can initialize the profile. The lifetime handler
queues initial navigation and closes views dropped during creation. Cookie
imports go to the chosen profile.
Keep this copy until that API is available upstream.

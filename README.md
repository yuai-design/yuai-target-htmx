# yuai-target-htmx

[htmx](https://htmx.org) target adapter for [Yuai](https://github.com/yuai-design/yuai).

Allows existing htmx applications to adopt Yuai on the backend without changing frontend synchronization immediately:
- `render_htmx_fragment` emits standard `hx-post`, `hx-target`, `hx-swap="outerHTML"`, `hx-trigger`, and `hx-vals` carrying an HMAC-signed `.ysnap` snapshot.
- `handle_htmx_event` verifies the snapshot, restores a stateless server `Vm`, dispatches the event, resolves any remote source demands/commands, and returns the updated htmx HTML fragment.
- When ready to migrate to client-side hydration and 0ms local signals, switch to [`yuai-bridge`](https://github.com/yuai-design/yuai-bridge) + [`yuai-target-web`](https://github.com/yuai-design/yuai-target-web) without rewriting your `.yuai` components.

## Testing

```bash
cargo test
```

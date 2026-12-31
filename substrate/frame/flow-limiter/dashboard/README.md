# Flow limiter dashboard

A page that shows how much of every flow limit of a chain is in use, which lanes are tripped, and how
many messages are waiting to be released. Temporary: to be removed before this is merged upstream.

It works with any chain that has `pallet-flow-limiter` as `FlowLimiter`, and only uses the metadata
of the chain. What is in use comes from the pallet's view function, so the page does not repeat its
math or need to know which block number it counts in.

```sh
bun install
bun dev                           # then open http://localhost:3000/?node=ws://127.0.0.1:9946
bun run build                     # or a static page, in dist
```

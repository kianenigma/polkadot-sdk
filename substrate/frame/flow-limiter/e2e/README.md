# Flow limiter, end to end

Runs Asset Hub Westend with the flow limiter in a local network, goes over limits in every way it
can, and checks what the chain does. Temporary: to be removed before this is merged upstream.

The network (`network.toml`) is Westend, Asset Hub with two collators, and Penpal, a chain whose
reserves Asset Hub holds. Limits are set the way governance would: as root, in a message from the
relay chain.

## Run it

Needs [bun](https://bun.sh), [zombienet](https://github.com/paritytech/zombienet) 1.3, and
`polkadot` (with its workers), `polkadot-omni-node` and `chain-spec-builder` in `PATH`.

```sh
# From the root of the repository
cargo build --release -p westend-runtime -p asset-hub-westend-runtime -p penpal-runtime \
  --features westend-runtime/fast-runtime,asset-hub-westend-runtime/fast-runtime

# Here
bun install
bun specs                         # writes the chain specs to .network
bun network                       # keeps running; parachains start after about 90 seconds
bun run test                      # in another shell, takes 35 minutes; can be repeated
```

The [dashboard](../dashboard) shows the limits while the tests run.

## What it covers

- `pallets.test.ts`: many accounts minting against a leaky lane, a breaker tripped by one large
  redemption, by many small ones and from within a batch, and withdrawals from staking and pools.
- `xcm.test.ts`: which moves of the native token each kind of program is counted for, messages over a
  limit from Penpal and from the relay chain, their release, local transfers, and refusals in a hook.

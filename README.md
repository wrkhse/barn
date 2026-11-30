# barn

barn is the sandbox and runtime-stall engine on a wrkhse machine. A project
ships a **stall**, an adapter holding only its own request handlers, background
jobs and events. barn starts each stall in its own sandboxed child process
under a grant, holds every listener, and brokers the network, secrets, webhooks
and MCP, so no project builds a daemon.

tack, chauffeur and sourcefed depend on barn, and a person or program reaches
it through `control` JSON-RPC, listeners and the CLI.

## Design

```mermaid
flowchart TB
    subgraph CON["Connections: how a person or program reaches barn"]
        T["tack, chauffeur, sourcefed"]
        CLI["CLI"]
        LI["listeners"]
        C["control JSON-RPC"]
        subgraph EXT["Extensions: what a project ships"]
            ST["stalls<br/>one per tool"]
            RT["runtime stalls<br/>Luau first"]
            subgraph CORE["Core: a sandbox and runtime-stall engine"]
                SU["supervisor"]
                SB["sandbox"]
                PR["stall protocol"]
            end
        end
    end
    T -- "runs Luau" --> RT
    CLI -- "starts a stall" --> ST
    LI -- "requests" --> ST
    C -- "requests" --> ST
    ST -- "one child each" --> SB
    SU -- "spawns" --> SB
    RT -- "messages" --> PR
```

Three rings. The **core** is a sandbox and runtime-stall engine: it starts each
stall, applies the grant and speaks the stall protocol. The **extensions**
are what a project ships: a stall per tool, plus runtime stalls that hold
plugin code, Luau first. The **connections** are how people and programs reach
them: tack, chauffeur and sourcefed, `control` JSON-RPC, the listeners
barn holds, and the CLI.

A stall ships logic only. barn owns everything the stall must not do itself:
starting and restarting it, the sockets, the sandbox, secrets, the network and
budgets. Starting a stall:

```mermaid
sequenceDiagram
    participant T as tack
    participant B as barn
    participant S as stall
    T->>B: barn stall start
    B-->>T: host.sock and token
    B->>S: spawn the sandboxed child
    S->>B: stall.start
    B-->>S: state path
```

## Install

With Rust 1.100.0 installed, install the CLI from the pinned source revision:

```sh
cargo install --git https://github.com/wrkhse/barn \
  --rev 521d5f88e565244e72cb2071815579afbb23a038 --locked barn
```

## Check the version

```text
$ barn --version
barn 0.1.0
```

## Write a stall in Rust

```toml
[dependencies]
barn-stall = { git = "https://github.com/wrkhse/barn", rev = "521d5f88e565244e72cb2071815579afbb23a038" }
```

The crate holds the [stall protocol](docs/stall-protocol.md)'s version, limits,
method names and message types.

## More

- [The plan](https://github.com/wrkhse/barn/issues/1)
- [Stall protocol](docs/stall-protocol.md)
- [Sandbox](docs/sandbox.md)
- [Slice 1](docs/plans/slices/slice-1.md)
- [Contributor and agent guidance](AGENTS.md)

## Roadmap

- [ ] Slice 1: a stall started in its own sandboxed child process
      ([barn#21](https://github.com/wrkhse/barn/issues/21))
- [ ] Runtime stalls, Luau first and QuickJS or V8 later
      ([barn#23](https://github.com/wrkhse/barn/issues/23))
- [ ] tack's Luau crate moved into barn
      ([barn#23](https://github.com/wrkhse/barn/issues/23))
- [ ] The grant contract
      ([barn#14](https://github.com/wrkhse/barn/issues/14))
- [ ] Steering rules that block, rewrite or ask
      ([barn#15](https://github.com/wrkhse/barn/issues/15))
- [ ] The approvals queue
      ([barn#16](https://github.com/wrkhse/barn/issues/16))
- [ ] The control contract
      ([barn#17](https://github.com/wrkhse/barn/issues/17))
- [ ] The broker, barn's only network exit
      ([barn#9](https://github.com/wrkhse/barn/issues/9))
- [ ] The MCP gateway
      ([barn#10](https://github.com/wrkhse/barn/issues/10))
- [ ] The sandbox that turns a grant into an OS policy
      ([barn#11](https://github.com/wrkhse/barn/issues/11))
- [ ] A conformance suite per protocol
      ([barn#12](https://github.com/wrkhse/barn/issues/12))
- [ ] The workhorse stall
      ([barn#13](https://github.com/wrkhse/barn/issues/13))

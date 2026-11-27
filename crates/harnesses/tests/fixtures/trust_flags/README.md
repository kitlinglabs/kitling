# Trust flag corpora

Used by `crates/harnesses/tests/trust_flags_corpus.rs` (docs/trust-flags-plan.md, Phase 0).

- `malicious/`: hand-written bundles, one per technique. Each `expected.toml` names every flag
  the bundle must raise (`kind`, `path`, optional `line` and `detail`) and, for lookalikes, the
  `library_names` to judge against. Hosts use `.test`; tokens are fake.
- `benign/`: 43 skills copied unchanged from
  [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent) at commit
  `58f3bf10c05315fe566bff4c8f9b922bab409b83`, MIT licence (each folder keeps a copy). Chosen to
  be awkward: security, forensics, DevOps, tunnels, payments and agent-tooling skills full of
  `curl`, `ssh`, tokens and scripts. Skills with their own licence file were left out.
- `benign_flags.snapshot`: the flags the benign corpus raises today. A change to it is a change
  in noise; review it like code. Refresh with
  `UPDATE_TRUST_FLAG_SNAPSHOT=1 cargo test -p harnesses --test trust_flags_corpus`.

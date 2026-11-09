# Preregistration amendment 1 — materialized-token counting

This amendment is recorded after original-dev generation began, but **before
any new activation observation or causal intervention output was inspected**.
The original protocol and preregistration are preserved verbatim. The original
activation-script SHA256 was
`0d2b3ad9a17fa7bb1b4e2678eb2f3c0d50f4dc82fa950c14f9709954cf2a89d4`.

Inspection of the *previous* experiment's saved causal counts exposed an
instrumentation assumption: layer 41 reported four changes for four selected
channels, not four times the full input token count. The pinned engine prunes
non-output positions at the last layer. The existing C++ callback already
loops over every actually materialized tensor position, so the intervention
is applied correctly; the new Python count assertion was too strong.

The sole executable change replaces:

```python
changes == len(input_tokens) * 16
```

with bounds and divisibility validation:

```python
16 <= changes <= len(input_tokens) * 16
changes % 16 == 0
```

Every causal record now logs both `materialized_positions_intervened` and
`input_token_count`. Actual callback counts remain recorded. In protocol step
5, "every prompt token" should therefore read "every materialized position;
the final layer can prune positions not needed for output logits." A physical
row edit would apply at all positions, including ones the engine safely prunes.

The three layers, sixteen-channel count, zeroing factor, attribution formula,
ranking, one-control cap, selection rules, all causal/full-answer promotion
gates, and held-out noninspection rule are **unchanged**. No intervention was
selected or altered in response to an observed causal outcome.

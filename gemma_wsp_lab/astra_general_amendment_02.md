# Conservative validity veto — capitalization is not reasoning

Recorded after the original development run, before any new causal outcomes.
The original exact scorer and frozen selection algorithm remain unchanged.

Two original-development answers are semantically correct but fail exact
matching only by initial capitalization:

| Case | Original | Gold |
| --- | --- | --- |
| logic-dev-08 | Red | red |
| causal-dev-07 | Drawer | drawer |

The strict preregistered score is 13/32. A secondary, post-hoc case-insensitive
sensitivity score is 15/32. That sensitivity score is not substituted for the
primary metric and does not rewrite the frozen run.

To avoid promoting formatting changes as improved reasoning, **a physical
candidate will additionally be vetoed unless at least two non-capitalization
failed decisions improve across two domains**. Cases `logic-dev-08` and
`causal-dev-07` cannot satisfy that requirement. This only makes the physical
candidate gate stricter, never more permissive. Every original gate still
applies, and channel selection, original scores, layers, factors, and controls
are unchanged.

This safeguard is outcome-informed by baseline outputs and is transparently
post-registration. It is a limitation of the pilot design, not a hidden
preregistered claim. Any downstream report must show both the strict count and
the capitalization sensitivity, and must not call capitalization fixes
reasoning improvements.

# Tiny synthetic embedding model (test fixture)

A 1 KB ONNX "model" with a 23-word WordPiece tokenizer, made only to test
Trantor's embedding pipeline end to end (tokenise, run ONNX with dynamic
batch/sequence sizes, pool, normalise, store, search). It is **not** a real
language model and contains no downloaded weights: token vectors are random,
except that water words (pump, pressure, reservoir...) share one direction
and party words (cake, picnic...) another, so "pump pressure" is nearer to a
reservoir document than to a picnic menu.

Regenerate with `python generate.py <out-dir>` (needs `onnx`, `numpy`,
`tokenizers`). Inputs: `input_ids`, `attention_mask`, `token_type_ids`
(int64, `[batch, seq]`); output `last_hidden_state` (`[batch, seq, 8]`).

import sys, numpy as np, onnx
from onnx import helper, TensorProto, numpy_helper
from tokenizers import Tokenizer, models, normalizers, pre_tokenizers, processors
out = sys.argv[1]
words = "pump pressure reservoir water drop night valve leak budget picnic menu food cake party station telemetry quality nitrate".split()
vocab = {t:i for i,t in enumerate(["[PAD]","[UNK]","[CLS]","[SEP]","[MASK]"] + words)}
tok = Tokenizer(models.WordPiece(vocab, unk_token="[UNK]"))
tok.normalizer = normalizers.BertNormalizer(lowercase=True)
tok.pre_tokenizer = pre_tokenizers.BertPreTokenizer()
tok.post_processor = processors.TemplateProcessing(single="[CLS] $A [SEP]", pair="[CLS] $A [SEP] $B [SEP]", special_tokens=[("[CLS]",2),("[SEP]",3)])
tok.save(f"{out}/tokenizer.json")
V, H = len(vocab), 8
rng = np.random.default_rng(0)
emb = rng.normal(size=(V,H)).astype(np.float32)
# topic structure: water words share a direction, party words another
water = ["pump","pressure","reservoir","water","drop","valve","leak","station","telemetry","quality","nitrate"]
for w in water: emb[vocab[w]] += np.array([3,0,0,0,0,0,0,0],np.float32)
for w in ["picnic","menu","food","cake","party"]: emb[vocab[w]] += np.array([0,3,0,0,0,0,0,0],np.float32)
temb = np.zeros((2,H),np.float32)
W = np.eye(H, dtype=np.float32)
nodes = [
  helper.make_node("Gather", ["emb","input_ids"], ["e1"], axis=0),
  helper.make_node("Gather", ["temb","token_type_ids"], ["e2"], axis=0),
  helper.make_node("Add", ["e1","e2"], ["e3"]),
  helper.make_node("MatMul", ["e3","W"], ["last_hidden_state"]),
]
B, S = "batch", "seq"
g = helper.make_graph(nodes, "tiny",
  [helper.make_tensor_value_info(n, TensorProto.INT64, [B,S]) for n in ["input_ids","attention_mask","token_type_ids"]],
  [helper.make_tensor_value_info("last_hidden_state", TensorProto.FLOAT, [B,S,H])],
  [numpy_helper.from_array(emb,"emb"), numpy_helper.from_array(temb,"temb"), numpy_helper.from_array(W,"W")])
m = helper.make_model(g, opset_imports=[helper.make_opsetid("",14)])
onnx.checker.check_model(m)
onnx.save(m, f"{out}/model.onnx")
print("ok", V, H)

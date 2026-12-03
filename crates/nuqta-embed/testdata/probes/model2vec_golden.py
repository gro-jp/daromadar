"""Golden vectors for nuqta-embed's StaticEmbedder (spec 02 §20.2, probe PE-1).

An independent, standard-library-only port of the inference of model2vec 0.11.0 (`StaticModel.encode` with the
model's defaults): tokenise with the model's `tokenizer.json` without special tokens (here: BertNormalizer,
BertPreTokenizer and WordPiece, ported from tokenizers 0.23.2), drop the unknown-token id, truncate to the model's
`max_length` (config `max_length`, else 512), average the rows of the `embeddings` tensor of `model.safetensors`,
and L2-normalise when config `normalize` is true. It reads the pinned files from the directories given on the command
line and writes JSON to stdout. Run with `python3 -I`.

usage: python3 -I model2vec_golden.py <model_id>=<dir> [<model_id>=<dir> ...] > model2vec_golden.json
"""

import json
import math
import struct
import sys
import unicodedata

TEXTS = [
    "The quick brown fox jumps over the lazy dog.",
    "What is the capital of France?",
    "Vector search finds the nearest neighbours of a query embedding.",
    "HNSW builds a layered proximity graph.",
    "Café au lait, naïve façade, résumé.",
    "東京は日本の首都です。",
    "Rust's ownership model prevents data races at compile time.",
    "Ollama runs large language models locally.",
    "def add(a, b): return a + b",
    "SELECT id, name FROM users WHERE age > 30;",
    "Prices rose 3.5% in the third quarter.",
    "She sells sea shells by the sea shore.",
    "Photosynthesis converts light energy into chemical energy.",
    "A bi-temporal graph records when facts were true and when they were known.",
    "Zero-knowledge proofs verify a statement without revealing it.",
    "I love pizza 🍕 and sushi 🍣!",
    "Wie geht es dir heute?",
    "¿Dónde está la biblioteca?",
    "Ünïcödé àccents are stripped.",
    "supercalifragilisticexpialidocious",
    "COVID-19 vaccines were developed rapidly.",
    "The mitochondria is the powerhouse of the cell.",
    "Tokenizers split words into subword units.",
    "Machine learning models need training data.",
    "How do I reset my password?",
    "Paris, London, Berlin and Rome are European capitals.",
    "e = mc^2",
    "Line one\nLine two\tTabbed",
    "    leading and trailing spaces    ",
    "a",
    "Static embeddings average one vector per token.",
    "The cat sat on the mat; the dog sat on the log.",
]


def is_whitespace(c):
    return c in "\t\n\r" or c.isspace() and unicodedata.category(c) in ("Zs", "Zl", "Zp") or c in "\x0b\x0c\x85"


def is_control(c):
    if c in "\t\n\r":
        return False
    return unicodedata.category(c).startswith("C")


def is_chinese(c):
    o = ord(c)
    return (
        0x4E00 <= o <= 0x9FFF
        or 0x3400 <= o <= 0x4DBF
        or 0x20000 <= o <= 0x2A6DF
        or 0x2A700 <= o <= 0x2B73F
        or 0x2B740 <= o <= 0x2B81F
        or 0x2B920 <= o <= 0x2CEAF
        or 0xF900 <= o <= 0xFAFF
        or 0x2F800 <= o <= 0x2FA1F
    )


def is_punc(c):
    return (c.isascii() and not c.isalnum() and 0x21 <= ord(c) <= 0x7E) or unicodedata.category(c).startswith("P")


def normalize(spec, text):
    assert spec["type"] == "BertNormalizer", spec
    if spec["clean_text"]:
        text = "".join(" " if is_whitespace(c) else c for c in text if not (ord(c) in (0, 0xFFFD) or is_control(c)))
    if spec["handle_chinese_chars"]:
        text = "".join(f" {c} " if is_chinese(c) else c for c in text)
    strip = spec["strip_accents"] if spec["strip_accents"] is not None else spec["lowercase"]
    if strip:
        text = "".join(c for c in unicodedata.normalize("NFD", text) if unicodedata.category(c) != "Mn")
    if spec["lowercase"]:
        text = text.lower()
    return text


def pre_tokenize(spec, text):
    assert spec["type"] == "BertPreTokenizer", spec
    words = []
    for chunk in text.split():
        cur = ""
        for c in chunk:
            if is_punc(c):
                if cur:
                    words.append(cur)
                    cur = ""
                words.append(c)
            else:
                cur += c
        if cur:
            words.append(cur)
    return words


def wordpiece(model, word):
    assert model["type"] == "WordPiece", model
    vocab = model["vocab"]
    unk = vocab[model["unk_token"]]
    if len(word) > model["max_input_chars_per_word"]:
        return [unk]
    out = []
    start = 0
    while start < len(word):
        end = len(word)
        found = None
        while start < end:
            sub = word[start:end]
            if start > 0:
                sub = model["continuing_subword_prefix"] + sub
            if sub in vocab:
                found = vocab[sub]
                break
            end -= 1
        if found is None:
            return [unk]
        out.append(found)
        start = end
    return out


def read_table(path):
    with open(path, "rb") as f:
        n = struct.unpack("<Q", f.read(8))[0]
        header = json.loads(f.read(n))
        t = header["embeddings"]
        assert t["dtype"] == "F32", t["dtype"]
        rows, dims = t["shape"]
        begin, end = t["data_offsets"]
        assert end - begin == rows * dims * 4
        base = 8 + n + begin
    return path, base, rows, dims


def row(table, i):
    path, base, rows, dims = table
    assert 0 <= i < rows
    with open(path, "rb") as f:
        f.seek(base + i * dims * 4)
        return struct.unpack(f"<{dims}f", f.read(dims * 4))


def embed(tok, table, config, text):
    unk = tok["model"]["vocab"][tok["model"]["unk_token"]]
    max_length = config.get("max_length", 512)
    ids = []
    for w in pre_tokenize(tok["pre_tokenizer"], normalize(tok["normalizer"], text)):
        ids.extend(wordpiece(tok["model"], w))
    ids = [i for i in ids[:max_length] if i != unk]
    assert ids, f"no known token in {text!r}"
    dims = table[3]
    acc = [0.0] * dims
    for i in ids:
        for j, x in enumerate(row(table, i)):
            acc[j] += x
    mean = [a / len(ids) for a in acc]
    if config.get("normalize", False):
        n = math.sqrt(sum(x * x for x in mean))
        mean = [x / n for x in mean]
    return ids, mean


def main(args):
    models = []
    for a in args:
        model_id, d = a.split("=", 1)
        tok = json.load(open(f"{d}/tokenizer.json", encoding="utf-8"))
        config = json.load(open(f"{d}/config.json", encoding="utf-8"))
        table = read_table(f"{d}/model.safetensors")
        assert table[3] == config["hidden_dim"]
        vectors = []
        token_ids = []
        for t in TEXTS:
            ids, v = embed(tok, table, config, t)
            token_ids.append(ids)
            vectors.append([float(f"{x:.7g}") for x in v])
        models.append(
            {
                "model_id": model_id,
                "dims": table[3],
                "normalize": config.get("normalize", False),
                "max_length": config.get("max_length", 512),
                "unk_id": tok["model"]["vocab"][tok["model"]["unk_token"]],
                "token_ids": token_ids,
                "vectors": vectors,
            }
        )
    json.dump(
        {
            "generator": "independent standard-library port of model2vec 0.11.0 StaticModel.encode (no special "
            "tokens, unknown token dropped, mean of the `embeddings` rows, L2 normalised per config.json); "
            "tokenizer steps ported from tokenizers 0.23.2 (BertNormalizer, BertPreTokenizer, WordPiece)",
            "probe": "PE-1",
            "texts": TEXTS,
            "models": models,
        },
        sys.stdout,
        ensure_ascii=False,
        separators=(",", ":"),
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main(sys.argv[1:])

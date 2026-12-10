"""Makes crates/rockchat/data/joypixels-picker.tsv: the emoji the reaction
picker offers, in JoyPixels' order and categories, each with its short name
(what's sent to the server) and words to find it by. Skin-tone variants are
left out. From Emoji Toolkit's emoji.json, like joypixels-shortcodes.py
(its non-artwork files are MIT-licensed: https://github.com/joypixels/emoji-toolkit).

    curl -LO https://raw.githubusercontent.com/joypixels/emoji-toolkit/master/emoji.json
    python3 -I scripts/joypixels-picker.py emoji.json > crates/rockchat/data/joypixels-picker.tsv
"""
import json
import sys

CATEGORIES = ["people", "nature", "food", "activity", "travel", "objects", "symbols", "flags"]

table = json.load(open(sys.argv[1], encoding="utf-8"))
entries = [
    e for e in table.values()
    if e["category"] in CATEGORIES
    and e.get("display", 1)
    and not e["code_points"]["diversity_parent"]
]
entries.sort(key=lambda e: (CATEGORIES.index(e["category"]), e["order"]))

print("# The reaction picker's emoji, from Emoji Toolkit's emoji.json (MIT); made by")
print("# scripts/joypixels-picker.py. One per line, tab-separated: category, short")
print("# name, the emoji, words to search by (its name, other short names, keywords).")
for e in entries:
    emoji = "".join(chr(int(c, 16)) for c in e["code_points"]["fully_qualified"].split("-"))
    name = e["shortname"].strip(":")
    words = [e["name"], *(a.strip(":") for a in e["shortname_alternates"]), *e["keywords"]]
    # JoyPixels tags keywords with the Unicode version (uc6, uc10…): not words.
    words = [w for w in words if not (w.startswith("uc") and w[2:].isdigit())]
    words = " ".join(dict.fromkeys(w.lower().replace("\t", " ") for w in words))
    print(f"{e['category']}\t{name}\t{emoji}\t{words}")

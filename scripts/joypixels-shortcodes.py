"""Makes crates/rockchat/data/joypixels-shortcodes.tsv: JoyPixels' emoji short
names (what Rocket.Chat's emoji picker writes, like :slight_smile:), each
with its emoji, from Emoji Toolkit's emoji.json (its non-artwork files are
MIT-licensed: https://github.com/joypixels/emoji-toolkit).

    curl -LO https://raw.githubusercontent.com/joypixels/emoji-toolkit/master/emoji.json
    python3 -I scripts/joypixels-shortcodes.py emoji.json > crates/rockchat/data/joypixels-shortcodes.tsv
"""
import json
import sys

table = json.load(open(sys.argv[1], encoding="utf-8"))
rows = {}
for entry in table.values():
    emoji = "".join(chr(int(c, 16)) for c in entry["code_points"]["fully_qualified"].split("-"))
    for name in [entry["shortname"], *entry["shortname_alternates"]]:
        rows.setdefault(name.strip(":"), emoji)

print("# JoyPixels short names and their emoji. From Emoji Toolkit's emoji.json (MIT);")
print("# made by scripts/joypixels-shortcodes.py. One per line: name, a tab, the emoji.")
for name in sorted(rows):
    print(f"{name}\t{rows[name]}")

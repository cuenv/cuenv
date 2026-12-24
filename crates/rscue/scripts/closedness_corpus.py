"""Closedness differential corpus for rscue, with expectations from stock CUE.

The cases come from the templates below; the expectations come from running a
stock `cue` v0.18.0 executable over each case. Both land under
`evaluator/tests/testdata/closedness/` and the Rust test
`evaluator/tests/closedness_differential.rs` replays them without needing `cue`.

    python3 -I scripts/closedness_corpus.py generate --cue /path/to/cue
    python3 -I scripts/closedness_corpus.py check --cue /path/to/cue

`generate` rewrites `cases.txtar` and `expected.jsonl`. `check` fails if either
differs from what the templates and the given `cue` produce, so the committed
expectations cannot drift from stock CUE.
"""
import argparse
import itertools
import json
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

DATA = Path(__file__).resolve().parent.parent / "evaluator" / "tests" / "testdata" / "closedness"
CUE_VERSION = "v0.18.0"

cases = []  # (name, source)
def add(name, body): cases.append((name, "package t\n\n" + body.strip() + "\n"))

# value kinds: definition text, plus extras
KINDS = {
 "defstruct":  ('#C: {a: true}', 'a'),
 "closecall":  ('#C: close({a: true})', 'a'),
 "opendef":    ('#C: {a: true, ...}', 'a'),
 "closeopen":  ('#C: close({a: true, ...})', 'a'),
 "pattern":    ('#C: {[=~"^a"]: true}', 'a'),
 "closepat":   ('#C: close({[=~"^a"]: true})', 'a'),
 "embedded":   ('#B: {a: true}\n#C: {#B, x: 1}', 'a'),
 "closeembed": ('#B: {a: true}\n#C: close({#B, x: 1})', 'a'),
 "nestedlit":  ('#C: {a: {b: true}}', None),
 "nestedclose":('#C: {a: close({b: true})}', None),
}
# wrappers produce y, with the value placed in y.v
WRAP = {
 "none":       '#C_DEF\ny: {v: #C & {a: true}}',
 "bare":       '#C_DEF\ny: {v: #C}',
 "opendef":    '#C_DEF\n#Good: {...}\ny: #Good & {v: #C}',
 "opendef_unify": '#C_DEF\n#Good: {...}\ny: #Good & {v: #C & {a: true}}',
 "opendef_fld":'#C_DEF\n#Good: {x: int}\ny: #Good & {x: 1, v: #C}',
 "opendef_nest":'#C_DEF\n#Good: {...}\ny: #Good & {w: {v: #C}}.w',
 "embed":      '#C_DEF\n#Good: {...}\ny: {#Good, v: #C}',
 "embedunify": '#C_DEF\n#Good: {...}\ny: {#Good} & {v: #C}',
 "closedwrap": '#C_DEF\n#W: {v: _}\ny: #W & {v: #C}',
 "closedwrap2":'#C_DEF\n#W: {v: #C}\ny: #W & {v: {}}',
 "defwrap":    '#C_DEF\n#W: {v: #C}\ny: #W',
 "openwrapdef":'#C_DEF\n#W: {v: _, ...}\ny: #W & {v: #C}',
 "list":       '#C_DEF\n#Good: {...}\ny: #Good & {v: [#C][0]}',
 "letwrap":    '#C_DEF\n#Good: {...}\ny: #Good & {let z = #C, v: z}',
 "twolevel":   '#C_DEF\n#Good: {...}\n#Outer: {...}\ny: #Outer & #Good & {v: #C}',
}
PROBES = {
 "extra":     'check: y.v & {zzz: true}',
 "extra_open":'check: y.v & {zzz: true, ...}',
 "known":     'check: y.v & {PROBEFIELD: true}',
 "closedprobe":'check: close(y.v) & {zzz: true}',
}
for (kn,(kd,kf)),(wn,w),(pn,p) in itertools.product(KINDS.items(), WRAP.items(), PROBES.items()):
    if pn=="known" and kf is None: continue
    if kf is None and "& {a: true}" in w: continue
    body = w.replace("#C_DEF", kd) + "\n" + p.replace("PROBEFIELD", kf or "a")
    add(f"matrix_{kn}_{wn}_{pn}", body)

# issue 929 repro family: close() arm of a disjunction
DISJ = {
 "closed_scoped": '#Closed: close({a: true, b!: string})\n#Scoped: {c: true, [!~"^(a|c)$"]: string}\n#T: #Closed | #Scoped',
 "closed_open":   '#Closed: close({a: true})\n#Scoped: {c: true}\n#T: #Closed | #Scoped',
 "closed_closed": '#Closed: close({a: true})\n#Other: close({c: true})\n#T: #Closed | #Other',
 "defs":          '#Closed: {a: true}\n#Other: {c: true}\n#T: #Closed | #Other',
 "same":          '#Closed: close({a: true})\n#T: #Closed | #Closed',
 "literal_arm":   '#Closed: close({a: true})\n#T: #Closed | {c: true}',
 "inline":        '#T: close({a: true}) | {c: true}',
 "default":       '#Closed: close({a: true})\n#T: *#Closed | {c: true}',
}
DWRAP = {"none": 'y: {v: #T & {a: true}}', "opendef": '#Good: {...}\ny: #Good & {v: #T & {a: true}}',
         "opendef_bare": '#Good: {...}\ny: #Good & {v: #T}'}
DPROBE = {"c": 'check: y.v & {c: true, ...}', "cclosed": 'check: y.v & {c: true}', "z": 'check: y.v & {zzz: true, ...}'}
for (dn,d),(wn,w),(pn,p) in itertools.product(DISJ.items(), DWRAP.items(), DPROBE.items()):
    add(f"disj_{dn}_{wn}_{pn}", f"{d}\n{w}\n{p}")

# issue 929 exact
add("issue929_exact", '''
#Closed: close({a: true, b!: string})
#Scoped: {c: true, [!~"^(a|c)$"]: string}
#T: #Closed | #Scoped
#Good: {...}
y: #Good & {v: #T & {a: true, b: "x"}}
check: y.v & {c: true, ...}
''')

# (#A & {}).t family: which nested structs stay open after #Def & {...}
AFTER = {
 "lit":        '#A: {t: {x: 1}}',
 "ref":        '#C: {x: 1}\n#A: {t: #C}',
 "close":      '#A: {t: close({x: 1})}',
 "closedef":   '#C: close({x: 1})\n#A: {t: #C}',
 "openellipsis":'#C: {x: 1}\n#A: {t: #C, ...}',
 "nested2":    '#A: {t: {u: {x: 1}}}',
 "nestedclose":'#A: {t: {u: close({x: 1})}}',
 "embedded":   '#B: {x: 1}\n#A: {t: {#B}}',
 "pattern":    '#A: {t: {[=~"^x"]: 1}}',
 "closepat":   '#A: {t: close({[=~"^x"]: 1})}',
}
USES = {
 "empty":  ('(#A & {})', 'extra'),
 "samelit":('(#A & {t: AFTERVAL})', 'extra'),
 "other":  ('(#A & {w: 1})', 'extra'),
}
for (an,a),(un,(u,_)) in itertools.product(AFTER.items(), USES.items()):
    tpath = "t.u" if an.startswith("nested2") or an=="nestedclose" else "t"
    val = {"lit":"{x: 1}","ref":"#C","close":"close({x: 1})","closedef":"#C","openellipsis":"#C","nested2":"{u: {x: 1}}","nestedclose":"{u: close({x: 1})}","embedded":"{#B}","pattern":'{[=~"^x"]: 1}',"closepat":'close({[=~"^x"]: 1})'}[an]
    if un=="samelit" and tpath=="t.u": val = {"nested2":"{u: {x: 1}}","nestedclose":"{u: close({x: 1})}"}[an]
    base = u.replace("AFTERVAL", val)
    for probe in ("extra: 1", "x: 1"):
        add(f"after_{an}_{un}_{probe.split(':')[0]}", f"{a}\nz: {base}.{tpath} & {{{probe}}}")
    add(f"after_{an}_{un}_closed", f"{a}\nz: {base}.{tpath} & #G\n#G: {{x: 1, extra: 2}}")
    add(f"after_{an}_{un}_open", f"{a}\nz: {base}.{tpath} & {{extra: 1, ...}}")

# plain closedness controls without wrappers
CTRL = {
 "def_extra": '#D: {a: 1}\nx: #D & {b: 2}',
 "def_ok": '#D: {a: 1}\nx: #D & {a: 1}',
 "def_nested": '#D: {a: {b: 1}}\nx: #D & {a: {c: 2}}',
 "def_nested_ok": '#D: {a: {b: 1}}\nx: #D & {a: {b: 1}}',
 "close_extra": 'x: close({a: 1}) & {b: 2}',
 "close_ok": 'x: close({a: 1}) & {a: 1}',
 "close_nested": 'x: close({a: {b: 1}}) & {a: {c: 2}}',
 "close_open_ell": 'x: close({a: 1, ...}) & {b: 2}',
 "def_ellipsis": '#D: {a: 1, ...}\nx: #D & {b: 2}',
 "def_pattern": '#D: {[=~"^a"]: 1}\nx: #D & {ab: 1}',
 "def_pattern_bad": '#D: {[=~"^a"]: 1}\nx: #D & {b: 1}',
 "def_pattern_neg": '#D: {[!~"^a"]: string}\nx: #D & {b: "s"}',
 "def_optional": '#D: {a?: int}\nx: #D & {a: 1}',
 "def_optional_bad": '#D: {a?: int}\nx: #D & {b: 1}',
 "def_required": '#D: {a!: int}\nx: #D & {a: 1}',
 "def_required_extra": '#D: {a!: int}\nx: #D & {a: 1, b: 2}',
 "embed_def": '#B: {a: 1}\n#D: {#B, b: 2}\nx: #D & {a: 1, b: 2}',
 "embed_def_bad": '#B: {a: 1}\n#D: {#B, b: 2}\nx: #D & {c: 3}',
 "embed_two": '#B: {a: 1}\n#E: {b: 2}\n#D: {#B, #E}\nx: #D & {a: 1, b: 2}',
 "embed_two_bad": '#B: {a: 1}\n#E: {b: 2}\n#D: {#B, #E}\nx: #D & {c: 3}',
 "embed_close": '#B: {a: 1}\nx: close({#B, b: 2}) & {a: 1, b: 2}',
 "embed_close_bad": '#B: {a: 1}\nx: close({#B, b: 2}) & {c: 3}',
 "embed_in_nested": '#B: {a: 1}\n#D: {n: {#B, b: 2}}\nx: #D & {n: {a: 1, b: 2}}',
 "embed_in_nested_bad": '#B: {a: 1}\n#D: {n: {#B, b: 2}}\nx: #D & {n: {c: 3}}',
 "def_in_def": '#A: {b: #B}\n#B: {c: 1}\nx: #A & {b: {c: 1}}',
 "def_in_def_bad": '#A: {b: #B}\n#B: {c: 1}\nx: #A & {b: {d: 1}}',
 "list_of_def": '#B: {c: 1}\nx: [...#B] & [{c: 1}]',
 "list_of_def_bad": '#B: {c: 1}\nx: [...#B] & [{d: 1}]',
 "map_of_def": '#B: {c: 1}\nx: {[string]: #B} & {k: {c: 1}}',
 "map_of_def_bad": '#B: {c: 1}\nx: {[string]: #B} & {k: {d: 1}}',
 "def_disj": '#A: {a: 1}\n#B: {b: 1}\nx: (#A | #B) & {a: 1}',
 "def_disj_bad": '#A: {a: 1}\n#B: {b: 1}\nx: (#A | #B) & {c: 1}',
 "def_disj_both": '#A: {a: 1}\n#B: {b: 1}\nx: (#A | #B) & {a: 1, b: 1}',
 "def_disj_amb": '#A: {a: 1}\n#B: {a: 1, b: int}\nx: (#A | #B) & {a: 1}',
 "def_disj_nested": '#A: {n: {a: 1}}\n#B: {n: {b: 1}}\nx: (#A | #B) & {n: {a: 1}}',
 "def_disj_nested_bad": '#A: {n: {a: 1}}\n#B: {n: {b: 1}}\nx: (#A | #B) & {n: {c: 1}}',
 "def_disj_wrap": '#A: {n: {a: 1}}\n#B: {n: {b: 1}}\n#G: {...}\nx: #G & {v: (#A | #B) & {n: {a: 1}}}\ny: x.v & {n: {zz: 1}}',
 "def_disj_wrap2": '#A: close({a: 1})\n#B: close({b: 1})\n#G: {...}\nx: #G & {v: (#A | #B) & {a: 1}}\ny: x.v & {b: 1}',
 "postfix_open": '#D: {a: 1}\nx: #D... & {b: 2}',
 "def_nested_opened": '#D: {n: {a: 1}}\nx: #D & {n: {b: 2}, ...}',
 "closed_embed_scalar": '#D: {a: 1}\nx: #D & {a: 1}\ny: x & {b: 2}',
 "close_then_open": 'x: close({a: 1})\ny: x & {b: 2, ...}',
 "closed_field_via_let": '#D: {a: 1}\nlet L = #D\nx: L & {b: 2}',
 "def_hidden": '_h: {a: 1}\n#D: close(_h)\nx: #D & {b: 2}',
 "close_hidden_ok": '_h: {a: 1}\nx: close(_h) & {a: 1}',
 "comp_in_def": '#D: {for k, v in {a: 1} {(k): v}}\nx: #D & {b: 2}',
 "comp_in_def_ok": '#D: {for k, v in {a: 1} {(k): v}}\nx: #D & {a: 1}',
 "if_in_def": '#D: {a: 1, if a == 1 {b: 2}}\nx: #D & {b: 2}',
 "if_in_def_bad": '#D: {a: 1, if a == 1 {b: 2}}\nx: #D & {c: 2}',
 "dyn_in_def": '#D: {("a"): 1}\nx: #D & {b: 2}',
 "dyn_in_def_ok": '#D: {("a"): 1}\nx: #D & {a: 1}',
}
for n,b in CTRL.items(): add("ctrl_"+n, b)

# open-definition wrappers combined with patterns and embeddings directly
add("wrap_pattern_scoped", '''
#Scoped: {c: true, [!~"^(a|c)$"]: string}
#Good: {...}
y: #Good & {v: #Scoped & {c: true, d: "x"}}
check: y.v & {a: true}
''')
add("wrap_pattern_scoped_ok", '''
#Scoped: {c: true, [!~"^(a|c)$"]: string}
#Good: {...}
y: #Good & {v: #Scoped & {c: true, d: "x"}}
check: y.v & {e: "s"}
''')
add("wrap_embed_closed_in_open", '''
#Inner: close({a: true})
#Outer: {#Inner, ...}
#Good: {...}
y: #Good & {v: #Outer}
check: y.v & {b: true}
''')
add("wrap_embed_open_in_closed", '''
#Inner: {a: true, ...}
#Outer: close({#Inner, x: 1})
#Good: {...}
y: #Good & {v: #Outer}
check: y.v & {b: true}
''')
add("wrap_cuenv_like_secret", '''
#Secret: close({resolver: string, ref: string})
#Passthrough: close({passthrough: true})
#Value: #Secret | #Passthrough | string
#Good: {...}
y: #Good & {env: {TOKEN: #Value & {resolver: "exec", ref: "x"}}}
check: y.env.TOKEN & {extra: true}
''')
add("wrap_cuenv_like_secret_ok", '''
#Secret: close({resolver: string, ref: string})
#Passthrough: close({passthrough: true})
#Value: #Secret | #Passthrough | string
#Good: {...}
y: #Good & {env: {TOKEN: #Value & {resolver: "exec", ref: "x"}}}
check: y.env.TOKEN & {resolver: "exec"}
''')

GAPS = {
 "gap_combined_definitions": '#P: {s: {a: 1, b: 2}}\n#Q: {s: {a: 1}}\nx: #P & #Q',
 "gap_embedded_def_in_struct": '#Meta: {meta: {a: 1}}\nm: {#Meta}\nv: m.meta & {extra: 1}',
 "gap_embedded_def_via_def": '#Meta: {meta: {a: 1}}\n#D: {#Meta}\nd: #D & {}\nv: d.meta & {extra: 1}',
 "gap_embedded_def_literal": '#Meta: {meta: {a: 1}}\nv: {#Meta}.meta & {extra: 1}',
}
for n,b in GAPS.items(): add(n, b)

# An incomplete value embedded in a struct (here the body of a comprehension yield) makes
# that struct incomplete, so consumers inside a definition stay incomplete, not an error.
PRODUCERS = {
    "interp": '"c \\(m) \\(w)"',
    "interp_only": '"\\(w)"',
    "call": "strings.ToUpper(w)",
    "marshal": "json.Marshal({worker: w})",
    "ref": "w",
    "concat": 'w + "x"',
    "plain": '"c \\(m)"',
}
CONSUMERS = {
    "join": 'out: strings.Join(_c, ",")',
    "index_concat": 'out: _c[0] + "x"',
    "len": "out: len(_c)",
    "first": "out: _c[0]",
    "replace": 'out: strings.Replace(_c[0], "a", "b", -1)',
    "interp": 'out: "x \\(_c[0])"',
}
INCOMPLETE_HOSTS = {
    "def": '#S: {{\n\tw: string\n\t_c: [for m in ["a"] {{{p}}}]\n\t{c}\n}}',
    "def_filled": '#S: {{\n\tw: string\n\t_c: [for m in ["a"] {{{p}}}]\n\t{c}\n}}\ns: #S & {{w: "k"}}',
    "regular": 's: {{\n\tw: string\n\t_c: [for m in ["a"] {{{p}}}]\n\t{c}\n}}',
    "regular_filled": 's: {{\n\tw: string\n\t_c: [for m in ["a"] {{{p}}}]\n\t{c}\n}}\nt: s & {{w: "k"}}',
}


def imports_for(text):
    names = [pkg for pkg in ("strings", "encoding/json") if pkg.split("/")[-1] + "." in text]
    return "import (\n" + "".join(f'\t"{n}"\n' for n in names) + ")\n" if names else ""

for (pn, pv), (cn, cv), (hn, hv) in itertools.product(
    PRODUCERS.items(), CONSUMERS.items(), INCOMPLETE_HOSTS.items()
):
    host = hv.format(p=pv, c=cv)
    add(f"incomplete_{pn}_{cn}_{hn}", imports_for(host) + host)

# A struct that only embeds a scalar is that scalar, also inside a definition that makes
# the struct closed.
SCALARS = {
    "str": ('{"c"}', "+ \"x\""),
    "int": ("{3}", "+ 1"),
    "float": ("{1.5}", "* 2.0"),
    "bool": ("{true}", "&& true"),
    "cmp": ("{3}", "< 4"),
    "eq": ('{"c"}', '== "c"'),
    "neg": ("{3}", "- 1"),
    "bound": ("{>3 & 5}", "+ 1"),
    "default": ('{*"a" | "b"}', '+ "x"'),
    "twice": ('{{"c"}}', '+ "x"'),
    "from_ref": ("{_v}", '+ "x"'),
}
SCALAR_HOSTS = {
    "def": '#S: {{\n\t_v: "q"\n\t_c: {s}\n\tout: _c {op}\n}}\ns: #S',
    "def_list": '#S: {{\n\t_v: "q"\n\t_c: [{s}]\n\tout: _c[0] {op}\n}}\ns: #S',
    "def_nested": '#S: {{\n\t_v: "q"\n\tn: {{c: {s}, out: c {op}}}\n}}\ns: #S',
    "def_close": '#S: close({{\n\t_v: "q"\n\t_c: {s}\n\tout: _c {op}\n}})\ns: #S',
    "def_open": '#S: {{\n\t_v: "q"\n\t_c: {s}\n\tout: _c {op}\n\t...\n}}\ns: #S & {{extra: 1}}',
    "def_unified": '#S: {{\n\t_v: "q"\n\t_c: {s}\n\tout: _c {op}\n}}\ns: #S & {{}}',
    "def_visible": '#S: {{\n\t_v: "q"\n\tc: {s}\n\tout: c {op}\n}}\ns: #S',
    "plain": 'S: {{\n\t_v: "q"\n\t_c: {s}\n\tout: _c {op}\n}}\ns: S',
}
for (sn, (sv, op)), (hn, hv) in itertools.product(SCALARS.items(), SCALAR_HOSTS.items()):
    add(f"scalar_{sn}_{hn}", hv.format(s=sv, op=op))

# close(#Def) closes the outermost struct only; the structs the definition declares inline
# are as open as in CUE, and definitions it references stay closed.
CLOSE_DEF_DECLS = {
    "inline": "#P: {s: {a: 1}, t: 2}",
    "ref": "#B: {a: 1}\n#P: {s: #B, t: 2}",
    "deep": "#P: {s: {u: {a: 1}}, t: 2}",
    "list": "#P: {l: [{a: 1}], t: 2}",
    "embed": "#B: {s: {a: 1}}\n#P: {#B, t: 2}",
}
CLOSE_DEF_USES = {
    "top_extra": "x: close(#P) & {z: 1}",
    "top_ok": "x: close(#P) & {t: 2}",
    "nested_extra": "x: close(#P) & {s: {z: 1}}",
    "nested_ok": "x: close(#P) & {s: {a: 1}}",
    "deep_extra": "x: close(#P) & {s: {u: {z: 1}}}",
    "list_extra": "x: close(#P) & {l: [{z: 1}]}",
    "after": "x: close(#P)\ny: x & {s: {z: 1}}",
    "after_top": "x: close(#P)\ny: x & {z: 1}",
    "def_wrap": "#W: close(#P)\ny: #W & {s: {z: 1}}",
    "def_wrap_top": "#W: close(#P)\ny: #W & {z: 1}",
    "open_wrapper": "#G: {...}\nx: #G & {v: close(#P)}\ny: x.v & {s: {z: 1}}",
    "twice": "x: close(close(#P)) & {s: {z: 1}}",
    "and_def": "#Q: {s: {z: 1}}\nx: close(#P) & #Q",
    "and_def_ok": "#Q: {s: {a: 1, z: 1}}\nx: close(#P) & #Q",
    "and_close": "#Q: {s: {z: 1}}\nx: close(#P) & close(#Q)",
    "inside": "x: close(#P & {s: {z: 1}})",
    "embed_in": "x: close({#P, w: 1})",
    "embed_in_nested": "x: close({#P, w: 1}) & {s: {z: 1}}",
}
for (dn, dv), (un, uv) in itertools.product(CLOSE_DEF_DECLS.items(), CLOSE_DEF_USES.items()):
    add(f"closedef_{dn}_{un}", dv + "\n" + uv)


def case_names_unique():
    seen = set()
    for name, _ in cases:
        assert name not in seen, name
        seen.add(name)


def render_cases():
    case_names_unique()
    return "".join(f"-- {name} --\n{source}" for name, source in cases)


def run_cue(cue, source):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "cue.mod").mkdir()
        (root / "cue.mod" / "module.cue").write_text(
            f'module: "example.com/closedness"\nlanguage: version: "{CUE_VERSION}"\n'
        )
        (root / "t.cue").write_text(source)
        done = subprocess.run(
            [cue, "export", "."], cwd=root, capture_output=True, text=True, timeout=120
        )
    if done.returncode != 0:
        return {"outcome": "reject"}
    return {"outcome": "accept", "value": json.loads(done.stdout)}


def render_expected(cue):
    version = subprocess.run([cue, "version"], capture_output=True, text=True).stdout
    if f"cue version {CUE_VERSION}" not in version:
        sys.exit(f"expected stock cue {CUE_VERSION}, got: {version.splitlines()[:1]}")
    case_names_unique()
    with ThreadPoolExecutor(os.cpu_count() or 2) as pool:
        results = list(pool.map(lambda c: run_cue(cue, c[1]), cases))
    lines = [
        json.dumps({"case": name, **result}, sort_keys=True)
        for (name, _), result in zip(cases, results)
    ]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("mode", choices=["generate", "check"])
    parser.add_argument("--cue", required=True, help="path to a stock cue v0.18.0 executable")
    args = parser.parse_args()
    outputs = {"cases.txtar": render_cases(), "expected.jsonl": render_expected(args.cue)}
    if args.mode == "generate":
        DATA.mkdir(parents=True, exist_ok=True)
        for name, text in outputs.items():
            (DATA / name).write_text(text)
        print(f"wrote {len(cases)} cases to {DATA}")
        return
    stale = [n for n, t in outputs.items() if not (DATA / n).exists() or (DATA / n).read_text() != t]
    if stale:
        sys.exit(f"out of date, run generate: {', '.join(stale)}")
    print(f"{len(cases)} cases match stock cue")


main()

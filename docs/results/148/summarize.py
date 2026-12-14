import json, glob, os, sys, collections
S = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))
def load(side):
    out = collections.defaultdict(lambda: collections.defaultdict(list))
    for f in sorted(glob.glob(f"{S}/linux-{side}/speed/engine-*.json")):
        d = json.load(open(f))
        mode = os.path.basename(f).split("-")[1]
        for op in d["ops"]:
            for lv in op["levels"]:
                key = (mode, op["op"], lv["clients"])
                out[key]["thr"].append(lv["throughput"])
                out[key]["p50"].append(lv["latency"]["p50_ns"] / 1e6)
                out[key]["p99"].append(lv["latency"]["p99_ns"] / 1e6)
    return out
b, a = load("before"), load("after")
print(f"{'mode':5} {'op':10} {'cl':>4} | {'before /s (min-max)':>22} | {'after /s (min-max)':>22} | ratio  | p99 ms b / a")
for key in sorted(set(b) | set(a), key=lambda k: (k[0], k[1], k[2])):
    if key not in b or key not in a: continue
    bt, at = b[key]["thr"], a[key]["thr"]
    rb = f"{min(bt):.0f}-{max(bt):.0f}"; ra = f"{min(at):.0f}-{max(at):.0f}"
    ratio = (sum(at)/len(at)) / (sum(bt)/len(bt))
    p99b = sum(b[key]["p99"])/len(b[key]["p99"]); p99a = sum(a[key]["p99"])/len(a[key]["p99"])
    print(f"{key[0]:5} {key[1]:10} {key[2]:>4} | {rb:>22} | {ra:>22} | {ratio:5.2f}x | {p99b:.2f} / {p99a:.2f}")

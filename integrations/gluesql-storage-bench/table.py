import re, sys
log = open(sys.argv[1]).read().splitlines()
res = {}
name = None
for line in log:
    m = re.match(r'^([a-z_]+)/([a-z-]+)\s*(time:.*)?$', line.strip())
    if m:
        name = (m.group(1), m.group(2))
        line = m.group(3) or ''
    m = re.search(r'time:\s+\[(\S+) (\S+) (\S+) (\S+) (\S+) (\S+)\]', line)
    if m and name:
        res[name] = (float(m.group(3)), m.group(4))
        name = None
backends = ["memory","varaq-memory","sqlite-memory","redb","sqlite-file","varaq-file","varaq-file-eventual"]
benches = ["insert_one","select_one","select_many","select_one_tainted","select_many_tainted","insert_one_pk","select_one_pk","select_many_pk"]
def fmt(v):
    if v is None: return "–"
    x, u = v
    return f"{x:.3g} {u}"
print("| benchmark | " + " | ".join(backends) + " |")
print("|---|" + "---:|"*len(backends))
for b in benches:
    print(f"| `{b}` | " + " | ".join(fmt(res.get((b,k))) for k in backends) + " |")

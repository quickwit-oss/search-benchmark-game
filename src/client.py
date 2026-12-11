import glob
import subprocess
import os
from os import path
import time
import json
import random
from collections import defaultdict

COMMANDS = os.environ['COMMANDS'].split(' ')

class SearchClient:

    def __init__(self, engine):
        self.engine = engine
        dirname = os.path.split(os.path.abspath(__file__))[0]
        dirname = path.dirname(dirname)
        dirname = path.join(dirname, "engines")
        cwd = path.join(dirname, engine)
        print(cwd)
        self.process = subprocess.Popen(["make", "--no-print-directory", "serve"],
            cwd=cwd,
            stdout=subprocess.PIPE,
            stdin=subprocess.PIPE)

    def query(self, query, command, filter_expr=""):
        if filter_expr:
            query_line = "%s\t%s\t%s\n" % (command, query, filter_expr)
        else:
            query_line = "%s\t%s\n" % (command, query)
        self.process.stdin.write(query_line.encode("utf-8"))
        self.process.stdin.flush()
        recv = self.process.stdout.readline().strip()
        if recv == b"UNSUPPORTED":
            return None
        cnt = int(recv)
        return cnt

    def close(self):
        self.process.stdin.close()
        self.process.stdout.close()

def drive(queries, client, command):
    for query in queries:
        start = time.monotonic()
        count = client.query(query.query, command, query.filter)
        stop = time.monotonic()
        duration = int((stop - start) * 1e6)
        yield (query, count, duration)

class Query(object):
    def __init__(self, query, tags, filter_expr=""):
        self.query = query
        self.tags = tags
        self.filter = filter_expr

    @property
    def display_key(self):
        if self.filter:
            return f"{self.query} | FILTER: {self.filter}"
        return self.query

def read_queries(query_spec):
    seen = {}
    ordered = []
    for token in query_spec.replace(",", " ").split():
        paths = sorted(glob.glob(token)) if glob.has_magic(token) else [token]
        if not paths:
            raise FileNotFoundError(f"No query files matched: {token}")
        for query_path in paths:
            with open(query_path) as f:
                for q in f:
                    q = q.strip()
                    if not q:
                        continue
                    c = json.loads(q)
                    query_str = c["query"]
                    filter_str = c.get("filter", "")
                    tags = c["tags"]
                    dedup_key = (query_str, filter_str)
                    if dedup_key in seen:
                        for tag in tags:
                            if tag not in seen[dedup_key].tags:
                                seen[dedup_key].tags.append(tag)
                    else:
                        query_obj = Query(query_str, list(tags), filter_str)
                        seen[dedup_key] = query_obj
                        ordered.append(query_obj)
    return ordered

# Print progress, borrowed from https://stackoverflow.com/questions/3173320/text-progress-bar-in-terminal-with-block-characters
def printProgressBar (progress, prefix = '', suffix = '', decimals = 1, length = 100, fill = '█', printEnd = "\r"):
    """
    Call in a loop to create terminal progress bar
    @params:
        progress    - Required  : current progress in [0,1] (Float)
        prefix      - Optional  : prefix string (Str)
        suffix      - Optional  : suffix string (Str)
        decimals    - Optional  : positive number of decimals in percent complete (Int)
        length      - Optional  : character length of bar (Int)
        fill        - Optional  : bar fill character (Str)
        printEnd    - Optional  : end character (e.g. "\r", "\r\n") (Str)
    """
    percent = ("{0:." + str(decimals) + "f}").format(100 * progress)
    filledLength = int(length * progress)
    bar = fill * filledLength + '-' * (length - filledLength)
    print(f'\r{prefix} |{bar}| {percent}% {suffix}', end = printEnd)
    # Print New Line on Complete
    if progress >= 1:
        print()

def load_index_stats(engine_dir, engine):
    stats_file = path.join(engine_dir, "index_stats.json")
    if os.path.exists(stats_file):
        with open(stats_file, "r") as f:
            stats = json.load(f)
    else:
        stats = {"engine": engine}
    idx_dir = path.join(engine_dir, "idx")
    if os.path.isdir(idx_dir) and "index_size_bytes" not in stats:
        total = 0
        by_ext = defaultdict(int)
        for root, _dirs, files in os.walk(idx_dir):
            for name in files:
                fp = path.join(root, name)
                try:
                    sz = os.path.getsize(fp)
                except OSError:
                    continue
                total += sz
                ext = path.splitext(name)[1] or "(none)"
                by_ext[ext] += sz
        stats["index_size_bytes"] = total
        stats["size_by_ext"] = dict(sorted(by_ext.items(), key=lambda kv: (-kv[1], kv[0])))
    return stats

def check_command_parity(command, results_commands, engines):
    mismatches = []
    if len(engines) < 2:
        return mismatches
    by_engine = {
        eng: {entry["query"]: entry["count"] for entry in results_commands[eng]}
        for eng in engines
    }
    all_queries = [entry["query"] for entry in results_commands[engines[0]]]
    for q in all_queries:
        counts = {eng: by_engine[eng].get(q, -1) for eng in engines}
        supported_vals = {v for v in counts.values() if v >= 0}
        if len(supported_vals) > 1:
            mismatches.append({"command": command, "query": q, "counts": counts})
    if mismatches:
        print(f"[PARITY WARNING] {command}: {len(mismatches)} count mismatch(es) across {engines}:")
        for m in mismatches[:10]:
            print(f"  - {m['query'][:100]} -> {m['counts']}")
        if len(mismatches) > 10:
            print(f"  ... and {len(mismatches) - 10} more")
    else:
        print(f"[PARITY OK] {command}: 0 count mismatches across {engines}")
    return mismatches

WARMUP_TIME = int(os.environ.get('WARMUP_TIME', '60'))
NUM_ITER = int(os.environ.get('NUM_ITER', '10'))

if __name__ == "__main__":
    import sys
    random.seed(2)
    query_path = sys.argv[1]
    engines = sys.argv[2:]
    queries = list(read_queries(query_path))

    details = {}
    index_stats = {}
    for engine in engines:
      dirname = os.path.split(os.path.abspath(__file__))[0]
      dirname = path.dirname(dirname)
      engine_dir = path.join(dirname, "engines", engine)
      details_file = path.join(engine_dir, "details.json")
      if os.path.exists(details_file):
        with open(details_file, "r") as f:
          details[engine] = json.loads(f.read())
      else:
        details[engine] = []
      index_stats[engine] = load_index_stats(engine_dir, engine)

    results = {}
    parity_mismatches = []
    for command in COMMANDS:
        results_commands = {}
        for engine in engines:
            engine_results = []
            query_idx = {}
            for query in queries:
                query_result = {
                    "query": query.display_key,
                    "tags": query.tags,
                    "count": 0,
                    "duration": []
                }
                if query.filter:
                    query_result["filter"] = query.filter
                query_idx[query.display_key] = query_result
                engine_results.append(query_result)
            print("======================")
            print("BENCHMARKING %s %s" % (engine, command))
            search_client = SearchClient(engine)
            queries_shuffled = list(queries[:])
            random.seed(2)
            random.shuffle(queries_shuffled)
            warmup_start = time.monotonic()
            printProgressBar(0, prefix = 'Warmup:', suffix = 'Complete', length = 50)
            while True:
                for _ in drive(queries_shuffled, search_client, command):
                    pass
                progress = min(1, (time.monotonic() - warmup_start) / WARMUP_TIME)
                printProgressBar(progress, prefix = 'Warmup:', suffix = 'Complete', length = 50)
                if progress == 1:
                    break
            printProgressBar(0, prefix = 'Run:   ', suffix = 'Complete', length = 50)
            for i in range(NUM_ITER):
                for (query, count, duration) in drive(queries_shuffled, search_client, command):
                    if count is None:
                        query_idx[query.display_key]["count"] = -1
                        query_idx[query.display_key]["duration"] = []
                    else:
                        query_idx[query.display_key]["count"] = count
                        query_idx[query.display_key]["duration"].append(duration)
                printProgressBar(float(i + 1) / NUM_ITER, prefix = 'Run:   ', suffix = 'Complete', length = 50)
            for query in engine_results:
                query["duration"].sort()
            results_commands[engine] = engine_results
            search_client.close()
        print(results_commands.keys())
        parity_mismatches.extend(check_command_parity(command, results_commands, engines))
        results[command] = results_commands
    if parity_mismatches:
        print(f"=== TOTAL PARITY WARNINGS: {len(parity_mismatches)} (see parity_mismatches in results.json) ===")
    with open("results.json" , "w") as f:
        json.dump(
            {
                "details": details,
                "index_stats": index_stats,
                "parity_mismatches": parity_mismatches,
                "results": results,
            },
            f,
            default=lambda obj: obj.__dict__,
        )

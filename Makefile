CORPUS := $(shell pwd)/corpus.json
WIKI_JSON := $(shell pwd)/wiki-articles.json
CORPUS_TRANSFORM := tools/corpus_transform/target/release/corpus_transform
export

WIKI_SRC = "https://www.dropbox.com/s/wwnfnu441w1ec9p/wiki-articles.json.bz2"

COMMANDS ?= TOP_10 TOP_100 TOP_1000 TOP_100_COUNT COUNT TOP_10_FF_COUNT TOP_100_FF_COUNT TOP_10_FF_MULTI_COUNT TOP_100_FF_MULTI_COUNT COUNT_JSON TOP_100_FF_COUNT_JSON
QUERIES ?= queries.txt queries-synthetic.txt queries-union-policy.txt queries-prod-logs.txt queries-range-intersection.txt queries-automaton.txt queries-filtered.txt queries-termset.txt queries-boolean-phrase.txt queries-log-text.txt

# ENGINES ?= tantivy-0.13 lucene-8.4.0 pisa-0.8.2 rucene-0.1 bleve-0.8.0-scorch rucene-0.1 tantivy-0.11 tantivy-0.14 tantivy-0.15 tantivy-0.16 tantivy-0.17 tantivy-0.18 tantivy-0.19
# ENGINES ?= tantivy-0.16 lucene-8.10.1 pisa-0.8.2 bleve-0.8.0-scorch bluge-0.2.2 rucene-0.1
# ENGINES ?= tantivy-0.16 tantivy-0.17 tantivy-0.18 tantivy-0.19
# ENGINES ?= tantivy-0.22 tantivy-0.24 tantivy-0.25 tantivy-main lucene-10.3.0 lucene-10.3.0-bp
ENGINES ?= tantivy-0.26 lucene-10.4.0 lucene-10.4.0-bp pisa-0.8.2 iresearch-26.03.1 infino-0.11.29-bp
PORT ?= 8080
WARMUP_TIME ?= 60
NUM_ITER ?= 10

help:
	@grep '^[^#[:space:]].*:' Makefile

all: index

$(CORPUS_TRANSFORM): tools/corpus_transform/Cargo.toml tools/corpus_transform/src/main.rs
	@echo "--- Building corpus_transform ---"
	@cd tools/corpus_transform && cargo build --release

$(WIKI_JSON):
	@echo "--- Downloading $(WIKI_SRC) ---"
	@curl -# -L "$(WIKI_SRC)" | bunzip2 -c > $(WIKI_JSON).tmp && mv $(WIKI_JSON).tmp $(WIKI_JSON)

corpus: $(WIKI_JSON) $(CORPUS_TRANSFORM)
	@echo "--- Transforming corpus ---"
	@$(CORPUS_TRANSFORM) < $(WIKI_JSON) > $(CORPUS).tmp && mv $(CORPUS).tmp $(CORPUS)

clean:
	@echo "--- Cleaning directories ---"
	@rm -fr results
	@for engine in $(ENGINES); do cd ${shell pwd}/engines/$$engine && make clean ; done

index:
	@echo "--- Indexing corpus ---"
	@for engine in $(ENGINES); do python3 tools/record_index_stats.py "$$engine" --corpus "$(CORPUS)" ; done

bench:
	@echo "--- Benchmarking ---"
	@rm -fr results
	@mkdir results
	@python3 src/client.py "$(QUERIES)" $(ENGINES)

compile:
	@echo "--- Compiling binaries ---"
	@for engine in $(ENGINES); do cd ${shell pwd}/engines/$$engine && make compile ; done

serve:
	@echo "--- Serving results ---"
	@cp results.json web/build/results.json
	@cd web/build && python3 -m http.server $(PORT)

.PHONY: compile index serve clean

compile:
	RUSTFLAGS='-C target-cpu=native' cargo build --release 1>&2

index:
	@if [ ! -d idx ]; then \
		rm -rf idx.tmp && \
		target/release/lince-index idx.tmp < $(CORPUS) && \
		mv idx.tmp idx; \
	fi

serve:
	@target/release/lince-serve idx

clean:
	rm -rf idx idx.tmp target

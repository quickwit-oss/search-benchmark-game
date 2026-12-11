use futures::executor::block_on;
use std::env;
use std::io::BufRead;
use std::path::Path;
use tantivy::schema::{Schema, FAST, INDEXED, STORED, STRING, TEXT};
use tantivy::{Index, IndexWriter, TantivyDocument};

fn main() {
    let args: Vec<String> = env::args().collect();
    main_inner(Path::new(&args[1])).unwrap();
}

fn create_schema() -> Schema {
    let mut schema_builder = Schema::builder();
    schema_builder.add_text_field("id", STORED);
    schema_builder.add_text_field("title", TEXT);
    schema_builder.add_text_field("body", TEXT);
    schema_builder.add_text_field("log_message", TEXT);
    schema_builder.add_text_field("log_text", TEXT);
    schema_builder.add_text_field("term_uniform", TEXT);
    schema_builder.add_text_field("term_clustered", TEXT);
    schema_builder.add_u64_field("sort_field", FAST);
    schema_builder.add_u64_field("num_rand", INDEXED);
    schema_builder.add_u64_field("num_asc", INDEXED);
    schema_builder.add_u64_field("num_rand_fast", INDEXED | FAST);
    schema_builder.add_u64_field("num_asc_fast", INDEXED | FAST);
    schema_builder.add_date_field("date_asc", INDEXED | FAST);
    schema_builder.add_date_field("date_noisy_asc", INDEXED | FAST);
    for field in [
        "str_unique",
        "str_alnum",
        "str_uniform_card10",
        "str_zipf_card10",
        "str_uniform_card100",
        "str_uniform_card1000",
        "str_uniform_card10000",
        "str_zipf_card10000",
        "str_uniform_card100000",
        "str_zipf_card100000",
        "nested_filter_card1",
        "nested_filter_card2",
        "nested_filter_card10",
        "nested_filter_card100",
        "nested_filter_card1000",
        "nested_filter_card10000",
    ] {
        schema_builder.add_text_field(field, STRING | FAST);
    }
    for suffix in ["0d1pct", "10pct", "90pct"] {
        schema_builder.add_u64_field(&format!("optional_{suffix}"), FAST);
        schema_builder.add_u64_field(&format!("multivalued_{suffix}"), FAST);
        schema_builder.add_json_field(&format!("multiple_columns_{suffix}"), TEXT | FAST);
    }
    schema_builder.add_json_field("json", STRING | FAST);
    schema_builder.build()
}

fn main_inner(output_dir: &Path) -> tantivy::Result<()> {
    env_logger::init();

    let schema = create_schema();
    let index = Index::create_in_dir(output_dir, schema.clone()).expect("failed to create index");

    let mut i = 0;
    {
        let mut index_writer = index
            .writer_with_num_threads(4, 2_000_000_000)
            .expect("failed to create index writer");
        let stdin = std::io::stdin();

        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            i += 1;
            if i % 100_000 == 0 {
                println!("{}", i);
            }
            let doc = TantivyDocument::parse_json(&schema, &line)?;
            index_writer.add_document(doc).unwrap();
        }

        index_writer.commit()?;
        index_writer.wait_merging_threads()?;
    }
    let segment_ids = index.searchable_segment_ids()?;
    let mut index_writer: IndexWriter<TantivyDocument> = index
        .writer(1_500_000_000)
        .expect("failed to create index writer");
    block_on(index_writer.merge(&segment_ids))?;
    block_on(index_writer.garbage_collect_files())?;
    Ok(())
}

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.UncheckedIOException;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Instant;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

import org.apache.lucene.analysis.Analyzer;
import org.apache.lucene.analysis.CharArraySet;
import org.apache.lucene.analysis.core.KeywordAnalyzer;
import org.apache.lucene.analysis.miscellaneous.PerFieldAnalyzerWrapper;
import org.apache.lucene.analysis.standard.StandardAnalyzer;
import org.apache.lucene.document.Document;
import org.apache.lucene.document.Field;
import org.apache.lucene.document.LongPoint;
import org.apache.lucene.document.NumericDocValuesField;
import org.apache.lucene.document.SortedDocValuesField;
import org.apache.lucene.document.SortedNumericDocValuesField;
import org.apache.lucene.document.StoredField;
import org.apache.lucene.document.StringField;
import org.apache.lucene.document.TextField;
import org.apache.lucene.index.IndexWriter;
import org.apache.lucene.index.IndexWriterConfig;
import org.apache.lucene.index.IndexWriterConfig.OpenMode;
import org.apache.lucene.store.Directory;
import org.apache.lucene.store.FSDirectory;
import org.apache.lucene.util.BytesRef;
import org.apache.lucene.util.ThreadInterruptedException;

import com.eclipsesource.json.Json;
import com.eclipsesource.json.JsonArray;
import com.eclipsesource.json.JsonObject;
import com.eclipsesource.json.JsonValue;

public class BuildIndex {

    static final String[] KEYWORD_FIELDS = {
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
    };

    static final String[] EXISTS_SUFFIXES = { "0d1pct", "10pct", "90pct" };

    static Analyzer createAnalyzer() {
        final StandardAnalyzer standardAnalyzer = new StandardAnalyzer(CharArraySet.EMPTY_SET);
        final KeywordAnalyzer keywordAnalyzer = new KeywordAnalyzer();
        final Map<String, Analyzer> perField = new HashMap<>();
        for (String field : KEYWORD_FIELDS) {
            perField.put(field, keywordAnalyzer);
            perField.put("json." + field, keywordAnalyzer);
        }
        perField.put("json.term_uniform", keywordAnalyzer);
        perField.put("json.term_clustered", keywordAnalyzer);
        return new PerFieldAnalyzerWrapper(standardAnalyzer, perField);
    }

    public static void main(String[] args) throws Exception {
        final Path outputPath = Paths.get(args[0]);

        final Analyzer analyzer = createAnalyzer();
        final IndexWriterConfig config = new IndexWriterConfig(analyzer)
                .setRAMBufferSizeMB(1024)
                .setOpenMode(OpenMode.CREATE);

        try (Directory dir = FSDirectory.open(outputPath);
                IndexWriter writer = new IndexWriter(dir, config);
                BufferedReader bufferedReader = new BufferedReader(new InputStreamReader(System.in))) {
            final BlockingQueue<String> workQueue = new ArrayBlockingQueue<>(1000);
            final AtomicBoolean done = new AtomicBoolean();

            final Thread[] threads = new Thread[Runtime.getRuntime().availableProcessors()];
            final AtomicInteger indexed = new AtomicInteger();
            for (int i = 0; i < threads.length; ++i) {
                threads[i] = new Thread(() -> {
                    final StoredField idField = new StoredField("id", "");
                    final TextField titleField = new TextField("title", "", Field.Store.NO);
                    final TextField bodyField = new TextField("body", "", Field.Store.NO);
                    final TextField logMessageField = new TextField("log_message", "", Field.Store.NO);
                    final TextField logTextField = new TextField("log_text", "", Field.Store.NO);
                    final TextField termUniformField = new TextField("term_uniform", "", Field.Store.NO);
                    final TextField termClusteredField = new TextField("term_clustered", "", Field.Store.NO);
                    final NumericDocValuesField sortField = new NumericDocValuesField("sort_field", 0L);

                    final LongPoint numRandField = new LongPoint("num_rand", 0L);
                    final LongPoint numAscField = new LongPoint("num_asc", 0L);
                    final NumericDocValuesField numRandFastField = new NumericDocValuesField("num_rand_fast", 0L);
                    final NumericDocValuesField numAscFastField = new NumericDocValuesField("num_asc_fast", 0L);
                    final LongPoint jsonNumRandField = new LongPoint("json.num_rand", 0L);
                    final LongPoint jsonNumAscField = new LongPoint("json.num_asc", 0L);
                    final NumericDocValuesField jsonNumRandFastField = new NumericDocValuesField("json.num_rand_fast", 0L);
                    final NumericDocValuesField jsonNumAscFastField = new NumericDocValuesField("json.num_asc_fast", 0L);

                    final LongPoint dateAscPoint = new LongPoint("date_asc", 0L);
                    final NumericDocValuesField dateAscFast = new NumericDocValuesField("date_asc", 0L);
                    final LongPoint dateNoisyAscPoint = new LongPoint("date_noisy_asc", 0L);
                    final NumericDocValuesField dateNoisyAscFast = new NumericDocValuesField("date_noisy_asc", 0L);

                    final StringField[] keywordIndexFields = new StringField[KEYWORD_FIELDS.length];
                    final SortedDocValuesField[] keywordFastFields = new SortedDocValuesField[KEYWORD_FIELDS.length];
                    final StringField[] jsonKeywordIndexFields = new StringField[KEYWORD_FIELDS.length];
                    final SortedDocValuesField[] jsonKeywordFastFields = new SortedDocValuesField[KEYWORD_FIELDS.length];
                    for (int k = 0; k < KEYWORD_FIELDS.length; ++k) {
                        keywordIndexFields[k] = new StringField(KEYWORD_FIELDS[k], "", Field.Store.NO);
                        keywordFastFields[k] = new SortedDocValuesField(KEYWORD_FIELDS[k], new BytesRef());
                        jsonKeywordIndexFields[k] = new StringField("json." + KEYWORD_FIELDS[k], "", Field.Store.NO);
                        jsonKeywordFastFields[k] = new SortedDocValuesField("json." + KEYWORD_FIELDS[k], new BytesRef());
                    }

                    final NumericDocValuesField[] optFields = new NumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] mvField0 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] mvField1 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final NumericDocValuesField[] mcOptFields = new NumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] mcMvField0 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] mcMvField1 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final NumericDocValuesField[] jsonOptFields = new NumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] jsonMvField0 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] jsonMvField1 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final NumericDocValuesField[] jsonMcOptFields = new NumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] jsonMcMvField0 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    final SortedNumericDocValuesField[] jsonMcMvField1 = new SortedNumericDocValuesField[EXISTS_SUFFIXES.length];
                    for (int e = 0; e < EXISTS_SUFFIXES.length; ++e) {
                        final String s = EXISTS_SUFFIXES[e];
                        optFields[e] = new NumericDocValuesField("optional_" + s, 0L);
                        mvField0[e] = new SortedNumericDocValuesField("multivalued_" + s, 0L);
                        mvField1[e] = new SortedNumericDocValuesField("multivalued_" + s, 0L);
                        mcOptFields[e] = new NumericDocValuesField("multiple_columns_" + s + ".optional", 0L);
                        mcMvField0[e] = new SortedNumericDocValuesField("multiple_columns_" + s + ".multivalued", 0L);
                        mcMvField1[e] = new SortedNumericDocValuesField("multiple_columns_" + s + ".multivalued", 0L);
                        jsonOptFields[e] = new NumericDocValuesField("json.optional_" + s, 0L);
                        jsonMvField0[e] = new SortedNumericDocValuesField("json.multivalued_" + s, 0L);
                        jsonMvField1[e] = new SortedNumericDocValuesField("json.multivalued_" + s, 0L);
                        jsonMcOptFields[e] = new NumericDocValuesField("json.multiple_columns_" + s + ".optional", 0L);
                        jsonMcMvField0[e] = new SortedNumericDocValuesField("json.multiple_columns_" + s + ".multivalued", 0L);
                        jsonMcMvField1[e] = new SortedNumericDocValuesField("json.multiple_columns_" + s + ".multivalued", 0L);
                    }

                    while (true) {
                        String line;
                        try {
                            line = workQueue.poll(100, TimeUnit.MILLISECONDS);
                        } catch (InterruptedException e) {
                            throw new ThreadInterruptedException(e);
                        }
                        if (line == null) {
                            if (done.get()) {
                                break;
                            } else {
                                continue;
                            }
                        }

                        line = line.trim();
                        if (line.isEmpty()) {
                            continue;
                        }
                        final JsonObject parsed = Json.parse(line).asObject();
                        final Document document = new Document();

                        idField.setStringValue(parsed.get("id").asString());
                        document.add(idField);

                        final JsonValue titleVal = parsed.get("title");
                        if (titleVal != null && !titleVal.isNull()) {
                            titleField.setStringValue(titleVal.asString());
                            document.add(titleField);
                        }

                        final JsonValue bodyVal = parsed.get("body");
                        bodyField.setStringValue(bodyVal != null ? bodyVal.asString() : parsed.get("text").asString());
                        document.add(bodyField);

                        final JsonValue logVal = parsed.get("log_message");
                        if (logVal != null && !logVal.isNull()) {
                            logMessageField.setStringValue(logVal.asString());
                            document.add(logMessageField);
                        }

                        final JsonValue logTextVal = parsed.get("log_text");
                        if (logTextVal != null && !logTextVal.isNull()) {
                            logTextField.setStringValue(logTextVal.asString());
                            document.add(logTextField);
                        }

                        final JsonValue termUniformVal = parsed.get("term_uniform");
                        if (termUniformVal != null && !termUniformVal.isNull()) {
                            termUniformField.setStringValue(termUniformVal.asString());
                            document.add(termUniformField);
                        }

                        final JsonValue termClusteredVal = parsed.get("term_clustered");
                        if (termClusteredVal != null && !termClusteredVal.isNull()) {
                            termClusteredField.setStringValue(termClusteredVal.asString());
                            document.add(termClusteredField);
                        }

                        sortField.setLongValue(parsed.getLong("sort_field", 0L));
                        document.add(sortField);

                        numRandField.setLongValue(parsed.getLong("num_rand", 0L));
                        document.add(numRandField);
                        numAscField.setLongValue(parsed.getLong("num_asc", 0L));
                        document.add(numAscField);
                        numRandFastField.setLongValue(parsed.getLong("num_rand_fast", 0L));
                        document.add(numRandFastField);
                        numAscFastField.setLongValue(parsed.getLong("num_asc_fast", 0L));
                        document.add(numAscFastField);

                        final JsonValue dateAscVal = parsed.get("date_asc");
                        if (dateAscVal != null && !dateAscVal.isNull()) {
                            final long epochMillis = Instant.parse(dateAscVal.asString()).toEpochMilli();
                            dateAscPoint.setLongValue(epochMillis);
                            dateAscFast.setLongValue(epochMillis);
                            document.add(dateAscPoint);
                            document.add(dateAscFast);
                        }

                        final JsonValue dateNoisyVal = parsed.get("date_noisy_asc");
                        if (dateNoisyVal != null && !dateNoisyVal.isNull()) {
                            final long epochMillis = Instant.parse(dateNoisyVal.asString()).toEpochMilli();
                            dateNoisyAscPoint.setLongValue(epochMillis);
                            dateNoisyAscFast.setLongValue(epochMillis);
                            document.add(dateNoisyAscPoint);
                            document.add(dateNoisyAscFast);
                        }

                        for (int k = 0; k < KEYWORD_FIELDS.length; ++k) {
                            final JsonValue val = parsed.get(KEYWORD_FIELDS[k]);
                            if (val != null && !val.isNull()) {
                                final String str = val.asString();
                                keywordIndexFields[k].setStringValue(str);
                                keywordFastFields[k].setBytesValue(new BytesRef(str));
                                document.add(keywordIndexFields[k]);
                                document.add(keywordFastFields[k]);
                            }
                        }

                        for (int e = 0; e < EXISTS_SUFFIXES.length; ++e) {
                            final String s = EXISTS_SUFFIXES[e];
                            final JsonValue optVal = parsed.get("optional_" + s);
                            if (optVal != null && !optVal.isNull()) {
                                optFields[e].setLongValue(optVal.asLong());
                                document.add(optFields[e]);
                            }
                            final JsonValue mvVal = parsed.get("multivalued_" + s);
                            if (mvVal != null && !mvVal.isNull()) {
                                final JsonArray arr = mvVal.asArray();
                                mvField0[e].setLongValue(arr.get(0).asLong());
                                mvField1[e].setLongValue(arr.get(1).asLong());
                                document.add(mvField0[e]);
                                document.add(mvField1[e]);
                            }
                            final JsonValue mcVal = parsed.get("multiple_columns_" + s);
                            if (mcVal != null && !mcVal.isNull()) {
                                final JsonObject obj = mcVal.asObject();
                                final JsonValue subOpt = obj.get("optional");
                                if (subOpt != null && !subOpt.isNull()) {
                                    mcOptFields[e].setLongValue(subOpt.asLong());
                                    document.add(mcOptFields[e]);
                                }
                                final JsonValue subMv = obj.get("multivalued");
                                if (subMv != null && !subMv.isNull()) {
                                    final JsonArray arr = subMv.asArray();
                                    mcMvField0[e].setLongValue(arr.get(0).asLong());
                                    mcMvField1[e].setLongValue(arr.get(1).asLong());
                                    document.add(mcMvField0[e]);
                                    document.add(mcMvField1[e]);
                                }
                            }
                        }

                        final JsonValue jsonVal = parsed.get("json");
                        if (jsonVal != null && !jsonVal.isNull()) {
                            final JsonObject j = jsonVal.asObject();
                            jsonNumRandField.setLongValue(j.getLong("num_rand", 0L));
                            document.add(jsonNumRandField);
                            jsonNumAscField.setLongValue(j.getLong("num_asc", 0L));
                            document.add(jsonNumAscField);
                            jsonNumRandFastField.setLongValue(j.getLong("num_rand_fast", 0L));
                            document.add(jsonNumRandFastField);
                            jsonNumAscFastField.setLongValue(j.getLong("num_asc_fast", 0L));
                            document.add(jsonNumAscFastField);

                            for (int k = 0; k < KEYWORD_FIELDS.length; ++k) {
                                final JsonValue val = j.get(KEYWORD_FIELDS[k]);
                                if (val != null && !val.isNull()) {
                                    final String str = val.asString();
                                    jsonKeywordIndexFields[k].setStringValue(str);
                                    jsonKeywordFastFields[k].setBytesValue(new BytesRef(str));
                                    document.add(jsonKeywordIndexFields[k]);
                                    document.add(jsonKeywordFastFields[k]);
                                }
                            }

                            final JsonValue jTermUniform = j.get("term_uniform");
                            if (jTermUniform != null && !jTermUniform.isNull()) {
                                for (JsonValue elem : jTermUniform.asArray()) {
                                    document.add(new StringField("json.term_uniform", elem.asString(), Field.Store.NO));
                                }
                            }
                            final JsonValue jTermClustered = j.get("term_clustered");
                            if (jTermClustered != null && !jTermClustered.isNull()) {
                                for (JsonValue elem : jTermClustered.asArray()) {
                                    document.add(new StringField("json.term_clustered", elem.asString(), Field.Store.NO));
                                }
                            }

                            for (int e = 0; e < EXISTS_SUFFIXES.length; ++e) {
                                final String s = EXISTS_SUFFIXES[e];
                                final JsonValue optVal = j.get("optional_" + s);
                                if (optVal != null && !optVal.isNull()) {
                                    jsonOptFields[e].setLongValue(optVal.asLong());
                                    document.add(jsonOptFields[e]);
                                }
                                final JsonValue mvVal = j.get("multivalued_" + s);
                                if (mvVal != null && !mvVal.isNull()) {
                                    final JsonArray arr = mvVal.asArray();
                                    jsonMvField0[e].setLongValue(arr.get(0).asLong());
                                    jsonMvField1[e].setLongValue(arr.get(1).asLong());
                                    document.add(jsonMvField0[e]);
                                    document.add(jsonMvField1[e]);
                                }
                                final JsonValue mcVal = j.get("multiple_columns_" + s);
                                if (mcVal != null && !mcVal.isNull()) {
                                    final JsonObject obj = mcVal.asObject();
                                    final JsonValue subOpt = obj.get("optional");
                                    if (subOpt != null && !subOpt.isNull()) {
                                        jsonMcOptFields[e].setLongValue(subOpt.asLong());
                                        document.add(jsonMcOptFields[e]);
                                    }
                                    final JsonValue subMv = obj.get("multivalued");
                                    if (subMv != null && !subMv.isNull()) {
                                        final JsonArray arr = subMv.asArray();
                                        jsonMcMvField0[e].setLongValue(arr.get(0).asLong());
                                        jsonMcMvField1[e].setLongValue(arr.get(1).asLong());
                                        document.add(jsonMcMvField0[e]);
                                        document.add(jsonMcMvField1[e]);
                                    }
                                }
                            }
                        }

                        try {
                            writer.addDocument(document);
                            final int numIndexed = indexed.getAndIncrement();
                            if (numIndexed % 100_000 == 0) {
                                System.out.println("Indexed: " + numIndexed);
                            }
                        } catch (IOException e) {
                            throw new UncheckedIOException(e);
                        }
                    }
                });
            }

            System.out.println("Index");
            for (Thread thread : threads) {
                thread.start();
            }
            String line;
            while ((line = bufferedReader.readLine()) != null) {
                workQueue.put(line);
            }
            done.set(true);
            for (Thread thread : threads) {
                thread.join();
            }
            System.out.println("Merge");
            writer.forceMerge(1, true);
        }
    }
}

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Instant;
import java.util.Set;

import org.apache.lucene.analysis.Analyzer;
import org.apache.lucene.document.LongPoint;
import org.apache.lucene.document.NumericDocValuesField;
import org.apache.lucene.index.DirectoryReader;
import org.apache.lucene.index.IndexReader;
import org.apache.lucene.queryparser.classic.ParseException;
import org.apache.lucene.queryparser.classic.QueryParser;
import org.apache.lucene.search.BooleanClause;
import org.apache.lucene.search.BooleanQuery;
import org.apache.lucene.search.ConstantScoreQuery;
import org.apache.lucene.search.FieldExistsQuery;
import org.apache.lucene.search.IndexSearcher;
import org.apache.lucene.search.Query;
import org.apache.lucene.search.Sort;
import org.apache.lucene.search.SortField;
import org.apache.lucene.search.TopFieldCollectorManager;
import org.apache.lucene.search.TopScoreDocCollectorManager;
import org.apache.lucene.search.similarities.BM25Similarity;
import org.apache.lucene.store.FSDirectory;

public class DoQuery {

    private static final Set<String> LONG_POINT_FIELDS = Set.of("num_rand", "num_asc");
    private static final Set<String> LONG_FAST_FIELDS = Set.of("num_rand_fast", "num_asc_fast", "sort_field");
    private static final Set<String> DATE_FIELDS = Set.of("date_asc", "date_noisy_asc");

    static class BenchmarkQueryParser extends QueryParser {
        BenchmarkQueryParser(String defaultField, Analyzer analyzer) {
            super(defaultField, analyzer);
            setAllowLeadingWildcard(true);
        }

        private Query buildExistsQuery(String field) {
            if (field.startsWith("multiple_columns_")) {
                return new BooleanQuery.Builder()
                        .add(new FieldExistsQuery(field + ".optional"), BooleanClause.Occur.SHOULD)
                        .add(new FieldExistsQuery(field + ".multivalued"), BooleanClause.Occur.SHOULD)
                        .build();
            }
            return new FieldExistsQuery(field);
        }

        @Override
        protected Query getWildcardQuery(String field, String termStr) throws ParseException {
            if ("*".equals(termStr) && field != null && !"*".equals(field)) {
                return buildExistsQuery(field);
            }
            return super.getWildcardQuery(field, termStr);
        }

        @Override
        protected Query getPrefixQuery(String field, String termStr) throws ParseException {
            if (termStr.isEmpty() && field != null && !"*".equals(field)) {
                return buildExistsQuery(field);
            }
            return super.getPrefixQuery(field, termStr);
        }

        @Override
        protected Query getRangeQuery(
                String field,
                String part1,
                String part2,
                boolean startInclusive,
                boolean endInclusive) throws ParseException {
            if (LONG_POINT_FIELDS.contains(field) || LONG_FAST_FIELDS.contains(field)) {
                long low = (part1 == null || "*".equals(part1)) ? Long.MIN_VALUE : Long.parseLong(part1);
                long high = (part2 == null || "*".equals(part2)) ? Long.MAX_VALUE : Long.parseLong(part2);
                if (!startInclusive && low != Long.MAX_VALUE) {
                    low += 1;
                }
                if (!endInclusive && high != Long.MIN_VALUE) {
                    high -= 1;
                }
                if (LONG_POINT_FIELDS.contains(field)) {
                    return LongPoint.newRangeQuery(field, low, high);
                }
                return NumericDocValuesField.newSlowRangeQuery(field, low, high);
            }
            if (DATE_FIELDS.contains(field)) {
                long low = (part1 == null || "*".equals(part1))
                        ? Long.MIN_VALUE
                        : Instant.parse(part1).toEpochMilli();
                long high = (part2 == null || "*".equals(part2))
                        ? Long.MAX_VALUE
                        : Instant.parse(part2).toEpochMilli();
                if (!startInclusive && low != Long.MAX_VALUE) {
                    low += 1;
                }
                if (!endInclusive && high != Long.MIN_VALUE) {
                    high -= 1;
                }
                return LongPoint.newRangeQuery(field, low, high);
            }
            return super.getRangeQuery(field, part1, part2, startInclusive, endInclusive);
        }
    }

    public static void main(String[] args) throws IOException, ParseException {
        IndexSearcher.setMaxClauseCount(16_384);
        final Path indexDir = Paths.get(args[0]);
        try (IndexReader reader = DirectoryReader.open(FSDirectory.open(indexDir));
                BufferedReader bufferedReader = new BufferedReader(new InputStreamReader(System.in))) {
            final IndexSearcher searcher = new IndexSearcher(reader);
            searcher.setQueryCache(null);
            searcher.setSimilarity(new BM25Similarity(0.9f, 0.4f));
            final QueryParser queryParser = new BenchmarkQueryParser("body", BuildIndex.createAnalyzer());
            String line;
            while ((line = bufferedReader.readLine()) != null) {
                final String[] fields = line.trim().split("\t");
                assert fields.length == 2;
                final String command = fields[0];
                final String queryStr = fields[1];
                final Query query = queryParser.parse(queryStr);
                final long count;
                switch (command) {
                case "COUNT":
                case "UNOPTIMIZED_COUNT":
                    count = searcher.count(query);
                    break;
                case "TOP_10":
                    searcher.search(query, new TopScoreDocCollectorManager(10, null, 10, false));
                    count = 1;
                    break;
                case "TOP_100":
                    searcher.search(query, new TopScoreDocCollectorManager(100, null, 100, false));
                    count = 1;
                    break;
                case "TOP_1000":
                    searcher.search(query, new TopScoreDocCollectorManager(1000, null, 1000, false));
                    count = 1;
                    break;
                case "TOP_10_COUNT":
                    count = searcher.search(query, new TopScoreDocCollectorManager(10, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                case "TOP_100_COUNT":
                    count = searcher.search(query, new TopScoreDocCollectorManager(100, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                case "TOP_1000_COUNT":
                    count = searcher.search(query, new TopScoreDocCollectorManager(1000, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                case "CONST_TOP_100":
                    searcher.search(new ConstantScoreQuery(query), new TopScoreDocCollectorManager(100, null, 100, false));
                    count = 1;
                    break;
                case "CONST_TOP_100_COUNT":
                    count = searcher.search(new ConstantScoreQuery(query), new TopScoreDocCollectorManager(100, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                case "TOP_10_FF": {
                    Sort sort = new Sort(new SortField("sort_field", SortField.Type.LONG, true));
                    searcher.search(query, new TopFieldCollectorManager(sort, 10, null, 10, false));
                    count = 1;
                    break;
                }
                case "TOP_100_FF": {
                    Sort sort = new Sort(new SortField("sort_field", SortField.Type.LONG, true));
                    searcher.search(query, new TopFieldCollectorManager(sort, 100, null, 100, false));
                    count = 1;
                    break;
                }
                case "TOP_1000_FF": {
                    Sort sort = new Sort(new SortField("sort_field", SortField.Type.LONG, true));
                    searcher.search(query, new TopFieldCollectorManager(sort, 1000, null, 1000, false));
                    count = 1;
                    break;
                }
                default:
                    System.out.println("UNSUPPORTED");
                    count = 0;
                    break;
                }
                System.out.println(count);
            }
        }
    }
}

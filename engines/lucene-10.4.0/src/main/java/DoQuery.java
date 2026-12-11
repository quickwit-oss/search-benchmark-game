import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Instant;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import org.apache.lucene.analysis.Analyzer;
import org.apache.lucene.analysis.TokenStream;
import org.apache.lucene.analysis.tokenattributes.CharTermAttribute;
import org.apache.lucene.document.LongPoint;
import org.apache.lucene.document.NumericDocValuesField;
import org.apache.lucene.index.DirectoryReader;
import org.apache.lucene.index.IndexReader;
import org.apache.lucene.index.LeafReaderContext;
import org.apache.lucene.index.MultiTerms;
import org.apache.lucene.index.Term;
import org.apache.lucene.index.Terms;
import org.apache.lucene.index.TermsEnum;
import org.apache.lucene.queryparser.classic.ParseException;
import org.apache.lucene.queryparser.classic.QueryParser;
import org.apache.lucene.search.BooleanClause;
import org.apache.lucene.search.BooleanQuery;
import org.apache.lucene.search.DocIdSetIterator;
import org.apache.lucene.search.FieldExistsQuery;
import org.apache.lucene.search.IndexSearcher;
import org.apache.lucene.search.MatchNoDocsQuery;
import org.apache.lucene.search.MultiPhraseQuery;
import org.apache.lucene.search.Query;
import org.apache.lucene.search.QueryVisitor;
import org.apache.lucene.search.ScoreMode;
import org.apache.lucene.search.Scorer;
import org.apache.lucene.search.Sort;
import org.apache.lucene.search.SortField;
import org.apache.lucene.search.TermInSetQuery;
import org.apache.lucene.search.TopFieldCollectorManager;
import org.apache.lucene.search.TopScoreDocCollectorManager;
import org.apache.lucene.search.Weight;
import org.apache.lucene.search.similarities.BM25Similarity;
import org.apache.lucene.store.FSDirectory;
import org.apache.lucene.util.Bits;
import org.apache.lucene.util.BytesRef;
import org.apache.lucene.util.StringHelper;

public class DoQuery {

    private static final Set<String> LONG_POINT_FIELDS = Set.of(
            "num_rand", "num_asc", "json.num_rand", "json.num_asc");
    private static final Set<String> LONG_FAST_FIELDS = Set.of(
            "num_rand_fast", "num_asc_fast", "sort_field", "json.num_rand_fast", "json.num_asc_fast");
    private static final Set<String> DATE_FIELDS = Set.of("date_asc", "date_noisy_asc");
    private static final Set<String> JSON_MIRRORED_FIELDS = Set.of(
            "num_rand", "num_asc", "num_rand_fast", "num_asc_fast",
            "str_unique", "str_alnum",
            "str_uniform_card10", "str_zipf_card10",
            "str_uniform_card100", "str_uniform_card1000",
            "str_uniform_card10000", "str_zipf_card10000", "str_uniform_card100000", "str_zipf_card100000",
            "nested_filter_card1", "nested_filter_card2",
            "nested_filter_card10", "nested_filter_card100",
            "nested_filter_card1000", "nested_filter_card10000",
            "optional_0d1pct", "optional_10pct", "optional_90pct",
            "multivalued_0d1pct", "multivalued_10pct", "multivalued_90pct",
            "multiple_columns_0d1pct", "multiple_columns_10pct", "multiple_columns_90pct",
            "term_uniform", "term_clustered");

    private static String rewriteQueryForJson(String expr) {
        StringBuilder out = new StringBuilder(expr.length() + 32);
        int i = 0;
        int n = expr.length();
        boolean inQuote = false;
        boolean inRegex = false;
        while (i < n) {
            char c = expr.charAt(i);
            if (inQuote) {
                out.append(c);
                if (c == '"') inQuote = false;
                i++;
                continue;
            }
            if (inRegex) {
                out.append(c);
                if (c == '\\' && i + 1 < n) {
                    i++;
                    out.append(expr.charAt(i));
                } else if (c == '/') {
                    inRegex = false;
                }
                i++;
                continue;
            }
            if (c == '"') {
                inQuote = true;
                out.append(c);
                i++;
                continue;
            }
            if (c == '/' && i > 0 && expr.charAt(i - 1) == ':') {
                inRegex = true;
                out.append(c);
                i++;
                continue;
            }
            boolean atBoundary = i == 0 || " \t+-(".indexOf(expr.charAt(i - 1)) >= 0;
            if (atBoundary && (Character.isLetter(c) || c == '_')) {
                int start = i;
                while (i < n) {
                    char ch = expr.charAt(i);
                    if (Character.isLetterOrDigit(ch) || ch == '_') {
                        i++;
                    } else {
                        break;
                    }
                }
                String ident = expr.substring(start, i);
                if (i < n && expr.charAt(i) == ':' && JSON_MIRRORED_FIELDS.contains(ident)) {
                    out.append("json.");
                }
                out.append(ident);
                continue;
            }
            out.append(c);
            i++;
        }
        return out.toString();
    }

    private static final String PHRASE_PREFIX_MARKER = "__PHRASE_PREFIX__";
    private static final Pattern PHRASE_PREFIX_SYNTAX = Pattern.compile("\"([^\"]+)\"\\*");
    private static final int PHRASE_PREFIX_MAX_EXPANSIONS = 50;
    private static final String TERM_SET_MARKER = "__TERM_SET__";
    private static final Pattern TERM_SET_SYNTAX =
            Pattern.compile("([A-Za-z0-9_.]+):\\s*IN\\s*\\[([^\\]]+)\\]");

    static final class PhrasePrefixQuery extends Query {
        private final String field;
        private final List<String> exactTerms;
        private final String lastPrefix;
        private final int maxExpansions;

        PhrasePrefixQuery(String field, List<String> exactTerms, String lastPrefix, int maxExpansions) {
            this.field = field;
            this.exactTerms = exactTerms;
            this.lastPrefix = lastPrefix;
            this.maxExpansions = maxExpansions;
        }

        @Override
        public Query rewrite(IndexSearcher searcher) throws IOException {
            Terms terms = MultiTerms.getTerms(searcher.getIndexReader(), field);
            if (terms == null) {
                return new MatchNoDocsQuery();
            }
            BytesRef prefixBytes = new BytesRef(lastPrefix);
            TermsEnum termsEnum = terms.iterator();
            List<Term> expanded = new ArrayList<>();
            if (termsEnum.seekCeil(prefixBytes) != TermsEnum.SeekStatus.END) {
                BytesRef current = termsEnum.term();
                while (current != null
                        && StringHelper.startsWith(current, prefixBytes)
                        && expanded.size() < maxExpansions) {
                    expanded.add(new Term(field, BytesRef.deepCopyOf(current)));
                    current = termsEnum.next();
                }
            }
            if (expanded.isEmpty()) {
                return new MatchNoDocsQuery();
            }
            MultiPhraseQuery.Builder builder = new MultiPhraseQuery.Builder();
            for (String exact : exactTerms) {
                builder.add(new Term(field, exact));
            }
            builder.add(expanded.toArray(new Term[0]));
            return builder.build();
        }

        @Override
        public void visit(QueryVisitor visitor) {
            if (visitor.acceptField(field)) {
                visitor.visitLeaf(this);
            }
        }

        @Override
        public String toString(String f) {
            return field + ":\"" + String.join(" ", exactTerms) + " " + lastPrefix + "\"*";
        }

        @Override
        public boolean equals(Object obj) {
            if (this == obj) return true;
            if (!(obj instanceof PhrasePrefixQuery other)) return false;
            return maxExpansions == other.maxExpansions
                    && field.equals(other.field)
                    && exactTerms.equals(other.exactTerms)
                    && lastPrefix.equals(other.lastPrefix);
        }

        @Override
        public int hashCode() {
            return Objects.hash(field, exactTerms, lastPrefix, maxExpansions);
        }
    }

    static class BenchmarkQueryParser extends QueryParser {
        private final List<List<String>> termSets = new ArrayList<>();

        BenchmarkQueryParser(String defaultField, Analyzer analyzer) {
            super(defaultField, analyzer);
            setAllowLeadingWildcard(true);
        }

        private String rewriteTermSets(String query) {
            termSets.clear();
            Matcher m = TERM_SET_SYNTAX.matcher(query);
            if (!m.find()) {
                return query;
            }
            StringBuffer sb = new StringBuffer();
            do {
                String field = m.group(1);
                String[] rawTerms = m.group(2).trim().split("\\s+");
                List<String> terms = new ArrayList<>(rawTerms.length);
                for (String t : rawTerms) {
                    if (!t.isEmpty()) {
                        terms.add(t);
                    }
                }
                int idx = termSets.size();
                termSets.add(terms);
                m.appendReplacement(sb, Matcher.quoteReplacement(field + ":\"" + TERM_SET_MARKER + idx + "\""));
            } while (m.find());
            m.appendTail(sb);
            return sb.toString();
        }

        private Query buildTermSetQuery(String field, String queryText) {
            int idx = Integer.parseInt(queryText.substring(TERM_SET_MARKER.length()));
            List<String> terms = termSets.get(idx);
            List<BytesRef> bytesRefs = new ArrayList<>(terms.size());
            for (String t : terms) {
                bytesRefs.add(new BytesRef(t));
            }
            return new TermInSetQuery(field, bytesRefs);
        }

        @Override
        public Query parse(String query) throws ParseException {
            String rewritten = rewriteTermSets(query);
            rewritten = PHRASE_PREFIX_SYNTAX.matcher(rewritten).replaceAll("\"" + PHRASE_PREFIX_MARKER + "$1\"");
            return super.parse(rewritten);
        }

        @Override
        protected Query getFieldQuery(String field, String queryText, boolean quoted) throws ParseException {
            if (quoted && queryText.startsWith(TERM_SET_MARKER)) {
                return buildTermSetQuery(field, queryText);
            }
            return super.getFieldQuery(field, queryText, quoted);
        }

        @Override
        protected Query getFieldQuery(String field, String queryText, int slop) throws ParseException {
            if (queryText.startsWith(TERM_SET_MARKER)) {
                return buildTermSetQuery(field, queryText);
            }
            if (queryText.startsWith(PHRASE_PREFIX_MARKER)) {
                String raw = queryText.substring(PHRASE_PREFIX_MARKER.length());
                List<String> tokens = new ArrayList<>();
                try (TokenStream ts = getAnalyzer().tokenStream(field, raw)) {
                    CharTermAttribute attr = ts.addAttribute(CharTermAttribute.class);
                    ts.reset();
                    while (ts.incrementToken()) {
                        tokens.add(attr.toString());
                    }
                    ts.end();
                } catch (IOException e) {
                    throw new ParseException("Failed to analyze phrase prefix: " + e.getMessage());
                }
                if (tokens.size() < 2) {
                    throw new ParseException("Phrase prefix requires at least 2 terms: " + raw);
                }
                List<String> exact = tokens.subList(0, tokens.size() - 1);
                String prefix = tokens.get(tokens.size() - 1);
                return new PhrasePrefixQuery(field, List.copyOf(exact), prefix, PHRASE_PREFIX_MAX_EXPANSIONS);
            }
            return super.getFieldQuery(field, queryText, slop);
        }

        private Query buildExistsQuery(String field) {
            if (field.startsWith("multiple_columns_") || field.startsWith("json.multiple_columns_")) {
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

    private static List<String> splitTopLevelClauses(String expr) {
        List<String> clauses = new ArrayList<>();
        int start = 0;
        int paren = 0;
        int bracket = 0;
        boolean inQuote = false;
        boolean inRegex = false;
        int n = expr.length();
        for (int i = 0; i < n; i++) {
            char c = expr.charAt(i);
            if (inQuote) {
                if (c == '"') {
                    inQuote = false;
                }
                continue;
            }
            if (inRegex) {
                if (c == '\\' && i + 1 < n) {
                    i++;
                    continue;
                }
                if (c == '/') {
                    inRegex = false;
                }
                continue;
            }
            if (c == '"') {
                inQuote = true;
            } else if (c == '/' && i > 0 && expr.charAt(i - 1) == ':') {
                inRegex = true;
            } else if (c == '(') {
                paren++;
            } else if (c == ')') {
                paren--;
            } else if (c == '[') {
                bracket++;
            } else if (c == ']') {
                bracket--;
            } else if ((c == ' ' || c == '\t') && paren == 0 && bracket == 0) {
                String tok = expr.substring(start, i).trim();
                String rest = expr.substring(i + 1).trim();
                if (tok.endsWith(":IN") && rest.startsWith("[")) {
                    continue;
                }
                if (!tok.isEmpty()) {
                    clauses.add(tok);
                }
                start = i + 1;
            }
        }
        String tail = expr.substring(start).trim();
        if (!tail.isEmpty()) {
            clauses.add(tail);
        }
        return clauses;
    }

    /**
     * Unordered, unscored LIMIT n: the first n live matches in doc order, stopping
     * as soon as they are found (SQL "... LIMIT 10" with no ORDER BY).
     * Returns the number of docs collected, i.e. min(n, total hits).
     */
    private static long firstN(IndexSearcher searcher, Query query, int n) throws IOException {
        final Weight weight = searcher.createWeight(searcher.rewrite(query), ScoreMode.COMPLETE_NO_SCORES, 1f);
        long collected = 0;
        for (LeafReaderContext ctx : searcher.getIndexReader().leaves()) {
            if (collected >= n) {
                break;
            }
            final Scorer scorer = weight.scorer(ctx);
            if (scorer == null) {
                continue;
            }
            final Bits liveDocs = ctx.reader().getLiveDocs();
            final DocIdSetIterator it = scorer.iterator();
            for (int doc = it.nextDoc(); doc != DocIdSetIterator.NO_MORE_DOCS && collected < n; doc = it.nextDoc()) {
                if (liveDocs == null || liveDocs.get(doc)) {
                    collected++;
                }
            }
        }
        return collected;
    }

    private static Query parseExpression(QueryParser queryParser, String expr) throws ParseException {
        String trimmed = expr.trim();
        if (trimmed.startsWith("MSM(") && trimmed.endsWith(")")) {
            String inner = trimmed.substring(4, trimmed.length() - 1);
            int semi = inner.indexOf(';');
            if (semi < 0) {
                throw new ParseException("Invalid MSM syntax: " + expr);
            }
            int minShouldMatch = Integer.parseInt(inner.substring(0, semi).trim());
            List<String> tokens = splitTopLevelClauses(inner.substring(semi + 1).trim());
            BooleanQuery.Builder builder = new BooleanQuery.Builder();
            for (String tok : tokens) {
                if ("OR".equals(tok)) {
                    continue;
                }
                builder.add(parseExpression(queryParser, tok), BooleanClause.Occur.SHOULD);
            }
            builder.setMinimumNumberShouldMatch(minShouldMatch);
            return builder.build();
        }
        return queryParser.parse(trimmed);
    }

    public static void main(String[] args) throws IOException, ParseException {
        IndexSearcher.setMaxClauseCount(16_384);
        final Path indexDir = Paths.get(args[0]);
        final Sort singleSort = new Sort(new SortField("sort_field", SortField.Type.LONG, true));
        final Sort multiSort = new Sort(
                new SortField("date_noisy_asc", SortField.Type.LONG, true),
                new SortField("sort_field", SortField.Type.LONG, true));
        try (IndexReader reader = DirectoryReader.open(FSDirectory.open(indexDir));
                BufferedReader bufferedReader = new BufferedReader(new InputStreamReader(System.in))) {
            final IndexSearcher searcher = new IndexSearcher(reader);
            searcher.setQueryCache(null);
            searcher.setSimilarity(new BM25Similarity(0.9f, 0.4f));
            final QueryParser queryParser = new BenchmarkQueryParser("body", BuildIndex.createAnalyzer());
            String line;
            while ((line = bufferedReader.readLine()) != null) {
                final String[] fields = line.trim().split("\t");
                assert fields.length == 2 || fields.length == 3;
                final String rawCommand = fields[0];
                final boolean useJson = rawCommand.endsWith("_JSON");
                final String command = useJson
                        ? rawCommand.substring(0, rawCommand.length() - 5)
                        : rawCommand;
                final String queryStr = useJson ? rewriteQueryForJson(fields[1]) : fields[1];
                final Query baseQuery = parseExpression(queryParser, queryStr);
                final Query query;
                if (fields.length == 3 && !fields[2].trim().isEmpty()) {
                    final String filterStr = useJson ? rewriteQueryForJson(fields[2].trim()) : fields[2].trim();
                    final Query filterQuery = parseExpression(queryParser, filterStr);
                    query = new BooleanQuery.Builder()
                            .add(baseQuery, BooleanClause.Occur.MUST)
                            .add(filterQuery, BooleanClause.Occur.FILTER)
                            .build();
                } else {
                    query = baseQuery;
                }
                final long count;
                switch (command) {
                case "COUNT":
                case "UNOPTIMIZED_COUNT":
                    count = searcher.count(query);
                    break;
                case "FIRST_10":
                    count = firstN(searcher, query, 10);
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
                case "TOP_1_FF": {
                    searcher.search(query, new TopFieldCollectorManager(singleSort, 1, null, 1, false));
                    count = 1;
                    break;
                }
                case "TOP_10_FF": {
                    searcher.search(query, new TopFieldCollectorManager(singleSort, 10, null, 10, false));
                    count = 1;
                    break;
                }
                case "TOP_100_FF": {
                    searcher.search(query, new TopFieldCollectorManager(singleSort, 100, null, 100, false));
                    count = 1;
                    break;
                }
                case "TOP_1000_FF": {
                    searcher.search(query, new TopFieldCollectorManager(singleSort, 1000, null, 1000, false));
                    count = 1;
                    break;
                }
                case "TOP_10_FF_COUNT": {
                    count = searcher.search(query, new TopFieldCollectorManager(singleSort, 10, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                }
                case "TOP_100_FF_COUNT": {
                    count = searcher.search(query, new TopFieldCollectorManager(singleSort, 100, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                }
                case "TOP_10_FF_MULTI": {
                    searcher.search(query, new TopFieldCollectorManager(multiSort, 10, null, 10, false));
                    count = 1;
                    break;
                }
                case "TOP_100_FF_MULTI": {
                    searcher.search(query, new TopFieldCollectorManager(multiSort, 100, null, 100, false));
                    count = 1;
                    break;
                }
                case "TOP_10_FF_MULTI_COUNT": {
                    count = searcher.search(query, new TopFieldCollectorManager(multiSort, 10, null, Integer.MAX_VALUE, false)).totalHits.value();
                    break;
                }
                case "TOP_100_FF_MULTI_COUNT": {
                    count = searcher.search(query, new TopFieldCollectorManager(multiSort, 100, null, Integer.MAX_VALUE, false)).totalHits.value();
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

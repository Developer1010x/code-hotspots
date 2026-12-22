# code-hotspots

[![ci](https://github.com/Developer1010x/code-hotspots/actions/workflows/ci.yml/badge.svg)](https://github.com/Developer1010x/code-hotspots/actions/workflows/ci.yml)

A Rust command-line tool that measures the cyclomatic and cognitive complexity of every
function in a repository, joins that with git history, and ranks the code most likely to
need attention: complicated functions that people keep having to change.

- **Languages:** Python, Rust, JavaScript, TypeScript (and TSX), Go, C, C++.
- **`scan`** measures files on disk. **`hotspots`** ranks a commit's functions and files by
  complexity, churn, recency and number of authors. **`diff`** fails a CI job when a change
  makes a function much more complex.
- **Output:** text, JSON, or SARIF 2.1.0 for code-scanning dashboards.
- **Tested claims:** the numbers are compared with radon, lizard and SonarSource's own test
  file, and the ranking is tested against later bug fixes in 14 public repositories. The
  short version: it does better than chance by a wide margin, but
  [not better than ranking files by length](#does-the-ranking-predict-bug-fixes).

[EXPLAINED.md](EXPLAINED.md) teaches the design.
[docs/COUNTING_RULES.md](docs/COUNTING_RULES.md) states what counts in each language.

## Quick start

Needs a Rust toolchain (built and tested with 1.94), a C compiler for the grammars, and git.

```bash
cargo install --path .

code-hotspots scan src                    # complexity only, no git
code-hotspots hotspots .                  # rank HEAD using the last year of history
code-hotspots diff origin/main            # exit 1 if a function got much worse
```

Output on [scrapy](https://github.com/scrapy/scrapy) at `585bfeca02`
(`code-hotspots hotspots scrapy --exclude 'tests/' --top 3`):

```
Functions at 585bfeca02
 score  cognitive  cyclomatic  changes  authors*  function
 12.74         28          23       14         4  ExecutionEngine.close_spider_async  scrapy/core/engine.py:944
 10.64         13           9       12         5  _ScrapyAgent._get_agent  scrapy/core/downloader/handlers/http11.py:922
 10.51         25          11        8         5  FeedExporter._export_item  scrapy/extensions/feedexport.py:975
* authors of the whole file

Files
 score  cognitive  cyclomatic  commits  authors    loc  file
 33.83        140         191       45        6   1166  scrapy/crawler.py
 33.76         81         141       35        8    850  scrapy/pipelines/files.py
 30.11        106         148       49        5   1147  scrapy/core/downloader/handlers/http11.py
```

### As a CI gate

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0        # a shallow clone has no merge base to compare with
- run: code-hotspots diff "origin/${{ github.base_ref }}" --format sarif > complexity.sarif
```

`diff` compares the merge base with the head. It lists existing functions whose cyclomatic or
cognitive complexity rose, and new functions over the limit. It exits with 1 if cognitive
complexity rose by more than `--max-increase` (default 5) or a new function has more than
`--max-new` (default 15). Exit status 2 means an error. Renamed files, and functions that
moved without other changes, are recognised.

## How the score works

```
score = ln(1 + complexity) * ln(1 + recent changes) * ln(1 + authors)
```

*Complexity* is cyclomatic plus cognitive. Each change counts 0.5^(age / 90 days), within a
window of 365 days before the analysed commit (`--half-life-days`, `--since-days`). The
formula has no fitted weights, and was fixed before the evaluation below was run.

| | per function | per file |
|---|---|---|
| changes | first-parent history, lines traced back patch by patch; a merged branch is one change | every non-merge commit |
| authors | not measured; the file's count is shown | distinct authors, after `.mailmap` |
| renames | followed (`git log -M`) | followed |

A shallow clone gives a warning in every format, because missing history looks like stable
code.

## Results

Everything here comes from the scripts in [`eval/`](eval), and the full output is in
[`eval/results`](eval/results). To repeat it:

```bash
cargo build --release
cd eval && uv sync
./fetch_repos.sh /some/dir            # 14 repositories at the pinned commits in repos.txt
export HOTSPOTS_REPOS=/some/dir
uv run python agreement.py
uv run python predict.py              # add --sample to print the commits used as a check
uv run python bench.py
```

### Do the numbers agree with other tools?

"Branching" leaves out functions that both tools score 1, which agree trivially.

**Cyclomatic, against lizard 1.26.2.** Lizard follows different rules in places. The last
two columns cover only functions free of the constructs that the two treat differently on purpose.

| corpus | functions matched | equal | equal, branching | left out as not comparable | equal, comparable | equal, comparable and branching |
|---|---|---|---|---|---|---|
| scrapy (Python) | 7,669 | 98.3% | 93.9% | none; `finally` adjusted | 100% | 100% of 2,161 |
| pytest (Python) | 6,769 | 98.6% | 94.8% | none; `finally` adjusted | 99.9% | 99.4% of 1,797 |
| libuv (C) | 3,092 | 93.8% | 88.8% | preprocessor lines | 100% | 100% of 1,484 |
| redis (C) | 12,701 | 96.7% | 95.0% | preprocessor lines | 99.95% | 99.9% of 8,045 |
| fmt (C++) | 3,167 | 95.0% | 83.5% | preprocessor lines | 99.3% | 97.5% of 798 |
| axios (JavaScript) | 1,790 | 87.0% | 65.8% | nested functions, default values | 99.9% | 99.7% of 365 |
| Vue core (TypeScript) | 6,300 | 91.5% | 70.4% | nested functions, default values, optional parameters | 99.8% | 99.3% of 900 |
| caddy (Go) | 3,903 | 86.6% | 80.3% | nested functions | 100% | 100% of 1,886 |
| tokio (Rust) | 8,106 | 88.1% | 59.7% | nested functions, closures, `where`, `match`, macros | 100% | 100% of 531 |

Where they differ:

- Lizard counts `finally`, `#if`, a Rust `where`, and JavaScript default values. This tool
  does not: none of them is a branch at run time, except arguably the last.
- Lizard gives closures and function literals their own rows. This tool folds them into the
  function around them, except named ones in JavaScript.
- **Some differences are misses by this tool.** In redis and fmt, macros used as syntax
  (`GET_NUMERIC_TYPE(value)` without a semicolon, `if FMT_CONSTEXPR20 (...)`) confuse the
  parser and branches are lost. The functions examined all carried `parse_error: true` in
  the JSON. That flag is set on 8.8% of functions in redis, 9.3% in fmt and 3.0% in libuv,
  and on none in the other six.
- Matching is by name and line, and fails for functions defined through macros: 1,597 of
  4,764 in fmt and 664 of 3,756 in libuv, mostly tests, were not compared.
- The Rust comparison is the weakest, as few functions there avoid all the listed constructs.

**Cyclomatic, against radon 6.0.1** (scrapy and pytest, 13,821 functions). Raw agreement is
only 59.6%, mostly because radon counts every `assert` and both projects have large pytest
suites. The rule differences (`assert`, `else` on loops and `try`, `case` guards, default values)
can be computed per function with Python's own `ast` module. After adding them, 99.93% are
equal. The 9 that remain are listed in the results file; the ones examined involve radon
skipping code in a class nested in a function, or its handling of `case _ if ...`.

**Cognitive, against the `cognitive_complexity` 1.3.0 package** (scrapy and pytest, 14,438
functions): 98.3% equal, 90.4% among branching ones. The package departs from the paper on
some constructs (it does not count `try ... else`, `match` or `async for`, for example).
On the 12,224 functions without any of those, 1,374 of them branching, all are equal. All 250
disagreements contain at least one such construct, or a possible recursion.

**Cognitive, against SonarSource's test file for its Python analyser:** 22 of 25 functions
equal. The three differences are recursion (their file marks it as a to-do),
a decorator that returns a conditional expression, which the paper's wording allows and Sonar's
code does not, and methods of a class inside a function, where Sonar resets nesting.
The worked examples printed in the paper all match and are part of the test suite.

### Does the ranking predict bug fixes?

Setup: rank the production source files of each repository as they were on 1 December 2025,
using only the year before. Then take the bug-fix commits of the next year and ask what share
of the files they touched was in the top 20% of the ranking. Means over 14 repositories, with
95% bootstrap intervals that resample repositories and then commits.

| ranking | top 20% of files | combined minus this | combined better in |
|---|---|---|---|
| **combined score** | **0.63** [0.57, 0.70] | | |
| lines of code | 0.66 [0.61, 0.72] | −0.03 [−0.08, +0.02] | 4 of 14 |
| complexity | 0.64 [0.57, 0.70] | −0.00 [−0.05, +0.05] | 6 of 14 |
| churn (commits) | 0.60 [0.54, 0.66] | +0.03 [−0.01, +0.09] | 10 of 14 |
| churn, recency-weighted | 0.59 [0.52, 0.66] | +0.04 [−0.01, +0.10] | 10 of 14 |
| random | 0.20 [0.20, 0.20] | +0.43 [+0.37, +0.50] | 14 of 14 |

**The combined score does not beat the simple baselines.** Sorting files by length did
slightly better on average, and no difference from complexity, length or churn is clear
of zero. The top fifth of files does hold about three times its share of fixes, but `wc -l`
finds it as well.

A long file has more room for bugs, and takes longer to read. If the budget is 20% of the
*lines* instead of 20% of the files, the picture changes:

| ranking | top 20% of lines | combined minus this |
|---|---|---|
| **combined score** | **0.24** [0.19, 0.30] | |
| churn (commits) | 0.25 [0.19, 0.31] | −0.01 [−0.04, +0.02] |
| churn, recency-weighted | 0.26 [0.20, 0.33] | −0.02 [−0.06, +0.01] |
| random | 0.20 [0.20, 0.20] | +0.04 [−0.02, +0.10] |
| complexity | 0.19 [0.16, 0.23] | +0.05 [+0.00, +0.09] |
| lines of code | 0.18 [0.13, 0.23] | +0.06 [+0.02, +0.10] |

Per line read, the combined score is ahead of size and complexity, level with churn, and not
clearly ahead of picking at random.

What follows for use: at file level, treat the ranking as a reading order with reasons
attached, not as a bug predictor. The function ranking has not been evaluated.

**What counts as a bug fix.** A non-merge commit whose subject has a word such as *fix*, *bug*,
*crash*, *leak*, *regression* or *race*, and no word such as *typo*, *lint* or *warning*, and which
touches 1 to 30 production files. The exact patterns are in
[`eval/predict.py`](eval/predict.py). Weaknesses:

- False positives. In a random sample of 60 (`predict.py --sample`), judged from the subject
  lines alone, 48 looked like fixes to behaviour; 4 fixed only a build, 3 were reverts of
  fixes, and 5 were something else.
- Fixes whose subject has none of the words are missed, and nobody measured how many.
- The file that is changed is not always the file that was wrong.
- Projects differ in habits: axios labels most commits `fix:`, Catch2 has 14 fixes in the year.
- Fixes and churn both follow developer activity, which favours churn. The repositories are
  popular and well kept, so the result may not carry over to others.

The repositories were chosen before any result was seen. A fifteenth, webpack, was dropped
because its download was too large for the connection. One setting changed
after a first run on eight repositories: files named `tests.rs` and the like were added to the
test-file pattern. The score and the bug-fix patterns did not change.

### Speed

| corpus | files | non-blank lines | `scan`, 10 threads | `scan`, 1 thread | lizard, 10 threads | `hotspots`, 10 threads |
|---|---|---|---|---|---|---|
| redis | 909 | 390,431 | 1.17 s (0.95–1.75) | 5.97 s (5.44–6.79) | 6.39 s (5.85–6.93) | 5.83 s (5.23–6.99) |
| tokio | 824 | 173,088 | 0.40 s (0.24–0.67) | 2.26 s (1.54–2.87) | 3.89 s (3.89–3.89) | 1.42 s (1.23–1.75) |
| scrapy | 557 | 95,274 | 0.43 s (0.35–0.55) | 1.30 s (1.12–1.87) | 2.82 s (2.78–2.87) | 2.53 s (2.09–2.64) |

Median wall-clock time of the whole process, with the range in brackets: 10 runs for `scan`, 5
for `hotspots`, 2 for lizard, after one warm-up run. Apple M4, 10 cores, 24 GB, macOS 26,
release build, files in the page cache, `eval/bench.py`. **The machine was busy with other work**
(load average 30 at the start and 23 at the end), so
these times are pessimistic and noisy, for both tools. Lizard is written in Python and
measures cyclomatic complexity only; it is there for scale. `hotspots` includes a year of
`git log -p`.

## Safety on untrusted repositories

`git log` can run programs named in a repository's own configuration. This tool starts git
without a shell, with a cleared environment, overrides the settings that run programs, and
never touches the working tree through git. A test plants a program in 14 such settings and
in four hooks, and checks that none runs. Symbolic links are not followed, traversal uses the heap so deep
nesting cannot overflow the stack, and names are escaped before they reach the terminal.
Files over 4 MiB, binary files and parses over 10 seconds are skipped with a warning.

## How this differs from cyclomatic-complexity-plugin

[cyclomatic-complexity-plugin](https://github.com/Developer1010x/cyclomatic-complexity-plugin)
is an earlier project of mine: a Clang plugin for C and C++.

| | the Clang plugin | code-hotspots |
|---|---|---|
| sees | the compiler's AST, after preprocessing, with types | the source text as written |
| needs | LLVM headers, and flags that make the file compile | nothing but the files |
| languages | C, C++ | seven |
| metrics | cyclomatic | cyclomatic, cognitive |
| history, ranking, diff | no | yes |
| macros and `#if` | exact, for one build configuration | all branches of `#if` seen; macros are a weak spot |
| lambdas | not scored | folded into the function around them |

For exact numbers on C or C++ that builds, use the plugin. No code is shared.

## Limitations

- No macro expansion and no types: see the results above, and
  [the rules](docs/COUNTING_RULES.md#what-the-parser-cannot-see).
- Recursion is detected only inside one file, and only for calls that syntax can resolve.
- `hotspots` and `diff` read commits. Uncommitted changes are not seen; `scan` does see them.
- Per-function history on projects that merge branches counts merges, not commits.
- A function rewritten at a very different length starts a new history.
- Files that `diff` has to skip give a warning, not a failure. The gate helps reviewers; it
  is not a security control.
- `.h` files are taken as C unless they contain lines that only C++ allows.
- Not implemented: configuration files, a baseline file, comments that switch a warning off,
  HTML output, Windows testing.

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

| file | contents |
|---|---|
| `src/lang.rs` | node kind to rule tables |
| `src/metrics.rs` | the complexity walker |
| `src/scan.rs` | finding files, workers |
| `src/git.rs`, `src/history.rs` | git processes, churn |
| `src/hotspots.rs`, `src/diff.rs` | ranking, comparison |
| `src/output.rs` | text, JSON, SARIF |

`tests/data/sarif-schema-2.1.0.json` is the unmodified OASIS schema, used to validate the
SARIF output.

## References

- G. Ann Campbell, *Cognitive Complexity: a new way of measuring understandability*,
  SonarSource, version 1.7, 2023. [PDF](https://www.sonarsource.com/docs/CognitiveComplexity.pdf)
- Thomas J. McCabe, *A Complexity Measure*, IEEE Transactions on Software Engineering, SE-2(4),
  1976.
- [SARIF 2.1.0](https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.html), OASIS.

MIT licence.

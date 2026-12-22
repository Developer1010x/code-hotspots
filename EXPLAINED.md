# code-hotspots, explained

A companion to the code. It assumes you can read Rust but have not worked with parsers or
defect prediction. Numbers are in the [README](README.md#results) and come from
[`eval/results`](eval/results); this file is about the reasons.

---

## 1. The question

A large code base has thousands of functions that could be cleaned up, and time for ten. A
complexity number alone is a poor guide: a horrible parser that nobody has touched for six
years costs nothing. A change count alone is a poor guide too: a version file changes every
week and is trivial. The usual proposal, popularised by Adam Tornhill's work on code as a
crime scene, is to look where the two meet: complicated code that people keep having to
change.

That is a hypothesis, not a fact. So the project has two halves: the tool, and a test of
whether its ranking says anything about the future.

## 2. Two kinds of complexity

**Cyclomatic complexity** (McCabe, 1976) counts independent paths: 1 plus the number of
decisions. It answers "how many tests to cover every branch?". It treats these as equal,
at 4 each:

```
switch (n) { case 1: ...; case 2: ...; case 3: ...; }

for (...) { for (...) { if (...) { ... } } }
```

**Cognitive complexity** (SonarSource) tries to answer "how hard is it to read?". It
charges 1 for a whole `switch`, and charges more for a branch the deeper it is nested, so
the two examples score 1 and 6. Neither is a law of nature. Both tend to grow with
plain length, which matters in section 7.

## 3. From source to numbers

```
bytes -> tree-sitter -> syntax tree -> Walker -> [Function { cyclomatic, cognitive }]
                                         ^
                               lang.rs: node kind -> Rule
```

tree-sitter gives a concrete syntax tree for each language with one API, and it recovers
from errors, so one bad line does not lose a file. Its cost is that it knows only grammar:
no types, no name resolution, no preprocessor.

The walker ([`src/metrics.rs`](src/metrics.rs)) has one loop for every language. What
differs is a table, `lang.rs`, that says `if_statement` in Go and `if_expression` in Rust
are both `Rule::If`. Structural differences that a table cannot express are handled where
they occur. For example, `else if` has three shapes:

| language | shape |
|---|---|
| Python | `elif_clause` nodes, siblings under the `if` |
| JavaScript, C, C++, Rust | `else_clause` holding an `if` |
| Go | the `alternative` field is itself an `if`, with no `else` node |

All three must cost the same, which is why the same chain is tested in each language.

### Nesting and nested functions in linear time

Each function-like node opens a `Frame`. The difficulty is that one `if` in a nested
function counts twice: in its own function at nesting 0, and in the outer one at a higher
nesting. Adding to every enclosing frame would be quadratic in depth.

Instead a frame keeps two numbers: the sum of increments (`cog`) and how many of them were
structural (`structural`). If the function sits `d` levels deep in its parent, each
structural increment costs exactly `d` more there. So closing a frame is

```
parent.cog += child.cog + child.structural * d
```

One multiplication, whatever the depth. The same trick handles the paper's exceptions: a
JavaScript function that only declares things must not add its level, but we know that only
once its whole body has been read. The level it would add is therefore held back
(`child_structural`) and settled when the frame closes.

### Runs of boolean operators

`a && b && c` parses as `(a && b) && c`. Counting nodes gives 2; the paper wants one per run.
On reaching an outermost logical operator, the walker reads the operators beneath it left
to right, looking through parentheses, and counts changes. A `!` or a call stops the look-through,
so whatever is inside starts a new run.

### Recursion

The paper wants +1 for each function on a call cycle. The walker records the calls that
syntax can resolve, builds a graph of the file, and finds strongly connected components with
Tarjan's algorithm. An ambiguous name gives no edge: a missed point is better than a wrong
one.

## 4. From history to churn

Two logs, because they need different views of history.

**Per file** uses every non-merge commit, so authors are the people who wrote the code.

**Per function** has to know where the function was at the time. Walking from the newest
commit to the oldest, `step_back` in [`src/history.rs`](src/history.rs) does two things with
each patch: checks whether a hunk touches the function's lines, and maps those lines to where
they were before the patch.

```
hunk  @@ -3,0 +4,2 @@     two lines were inserted after line 3
function now at 10-20  -> untouched, and it was at 8-18 before
```

This is exact only if each patch leads to the next, so it needs a linear history. That is
what `--first-parent` gives: the main branch, with each merge as one combined change. The
price is that a merged branch of ten commits counts as one change, and that a merge would
credit the wrong person, which is why the author count shown for a function is that of its
file.

`git log -L` can follow one function, but needs one traversal per function. Here one pass
serves all of them.

When a function's whole text is new, there is a judgement to make. If the hunk replaced
something of similar size, it is treated as a rewrite and followed. Otherwise the function
starts there.

## 5. The score

```
ln(1 + complexity) * ln(1 + recent changes) * ln(1 + authors)
```

- *complexity* is cyclomatic plus cognitive.
- *recent changes* gives each change a weight that halves every 90 days.
- *Product*, so that code with no changes scores 0 however complex it is.
- *Logs*, since all three have long tails and one huge file would otherwise fill the list.

There are no fitted weights. The formula was fixed before the evaluation ran and left alone
afterwards. Tuning it on the repositories used to judge it would make the result
meaningless.

## 6. Reading a repository you do not trust

Running `git log` in a directory can execute code. `.git/config` may name a pager, an
external diff program, a text converter, a filesystem monitor or a GPG program, and
`.gitattributes` selects which files they apply to. A CI job that analyses pull requests
must assume the worst.

- git is started directly, never through a shell, with a cleared environment.
- Settings that run programs are overridden, and `--no-ext-diff --no-textconv` is passed.
- Files are read with `git cat-file`, which returns stored bytes. Commands that look at the
  working tree (`status`, `diff`) can run clean filters, so they are not used. This is
  also why `hotspots` looks at commits and not at uncommitted edits.
- A revision typed by the user goes to `rev-parse --end-of-options` once. After that only
  the resulting hash is used.
- Patch bodies are skipped by line count, not by looking for the next header, so a file that
  contains `diff --git` cannot fake history.

`tests/hostile.rs` plants a program in each of those settings and checks that none runs, and
then checks that plain git does run it, so the test cannot pass by accident.

Parsing has its own risks. Recursion on a tree tens of thousands of levels deep overflows the stack, so
every traversal uses a heap-allocated stack. Files over 4 MiB, and parses over 10 seconds,
are skipped with a warning. File names are escaped before printing, because a name can hold
terminal control codes.

## 7. Does it work?

Two separate questions.

**Are the numbers right?** Agreement with one other tool proves little, since tools count
differently on purpose. The method is: compare, list the documented rule differences, compute
from an independent parser (Python's `ast`) what those differences should amount to, and see
what is left over. What is left is either a bug or something not understood.

**Is the ranking useful?** Take the code as it was on 1 December 2025 and rank it using only
the year before. Then look at the next year: what share of the file touches made by bug-fix
commits falls in the top 20% of files?

The baselines are what make this informative. Beating a random order is easy. The hard ones
are lines of code and churn alone, which need no parser at all. The README reports how the
combined score fares against each, including where it does not win.

Two cautions when reading it:

- *Top 20% of files* favours big files: a file ten times longer has ten times the room for
  bugs. The second table spends a budget of 20% of the *lines*, which is closer to asking
  what a reviewer gets per hour.
- The resampling draws whole commits, not touches, because files fixed together are not
  independent; for the average it also draws repositories. With this few repositories the
  intervals are wide, and that is the honest answer.

## 8. Questions you may be asked

**Why not extend the Clang plugin?** It sees the code after preprocessing, with types, which
is better for C and C++. But it needs a working build and covers two languages. Ranking a
repository, or its state a year ago, needs something that reads files without building them.

**Why tree-sitter and not regular expressions or each language's own parser?** Token counting,
as lizard does, goes surprisingly far for cyclomatic complexity, but it cannot see nesting,
which cognitive complexity needs. Native parsers would mean seven toolchains and would refuse
code with errors.

**Why does a nested function count in its parent for one metric and not for the other?**
Cyclomatic complexity is about paths through one function, and defining a function runs
nothing. Cognitive complexity is about what the reader has in view, and the paper says nested
functions count.

**How do you know the walk is linear?** Each node is entered once, frames close in constant
time, and each operator belongs to one run. An early version searched upwards for the
enclosing reported function on every nested closure, which was quadratic; the deep-nesting
timings showed it.

**Why is the output the same whatever the number of threads?** Workers take files in any
order, and the results are sorted by path before anything else happens. Ties in the ranking
fall back to complexity and then to position. A test compares runs with 1 and 8 threads.

**What does `diff` compare?** The merge base with the head, not the tip of the base branch, so
changes others merged meanwhile are not blamed on you. Functions are paired by name and text,
then by name, then by text, so a moved or renamed function is not reported as new.

**How could someone get past the gate?** Many small rises across several pull requests,
branches hidden in a macro, or a file pushed over the size limit, which only warns. It is a
prompt for reviewers, not a security control.

**What would you do next?** Judge the function ranking as well as the file ranking, which
needs bug fixes mapped to functions, and compare with a model fitted on some repositories and
tested on others.

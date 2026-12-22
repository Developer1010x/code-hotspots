# Counting rules

Every rule below has a test in [`tests/rules.rs`](../tests/rules.rs). The mapping from
grammar nodes to rules is the table in [`src/lang.rs`](../src/lang.rs).

## What gets a row

- A function with declaration syntax always gets its own row, nested or not.
- A lambda, closure, function literal or arrow function is folded into the function
  around it. Two exceptions: if nothing encloses it, it gets a row; and in JavaScript and
  TypeScript it gets a row when it is bound to a name (`const f = () => ...`, a class
  field, an object key, an assignment), because that is how functions are written there.
- `S() = default;`, `= delete`, `= 0`, trait signatures and other bodiless declarations
  get no row.

## Cyclomatic complexity

1 for the function, plus 1 for each of these in its own body. Decisions in a nested
function that has its own row belong to that row only, so a file's total counts each
decision once.

| construct | Python | Rust | JS / TS | Go | C / C++ |
|---|---|---|---|---|---|
| `if`, `else if` | yes, and `elif` | yes, including `if let` | yes | yes | yes |
| `else` | no | no | no | no | no |
| loops | `for`, `while` | `for`, `while`, `loop` | `for`, `for in/of`, `while`, `do` | `for` | `for`, range `for`, `while`, `do` |
| each arm | `case` | match arm | `case` | `case` in `switch`, type switch and `select` | `case` |
| default arm | not counted: `_` or a bare name, without a guard | not counted: `_` without a guard | not counted | not counted | not counted |
| arm guard | +1 | +1 | | | |
| handler | `except`, `except*` | | `catch` | | `catch` |
| ternary | `a if b else c` | | `? :` | | `? :`, and GNU `?:` |
| boolean operators | each `and`, `or` | each `&&`, `\|\|`, also in `if let` chains | each `&&`, `\|\|`, `??`, `&&=`, `\|\|=`, `??=` | each `&&`, `\|\|` | each `&&`, `\|\|`, `and`, `or` |
| comprehension | each `for`, each `if` | | | | |
| short-circuit exit | | `?`, `let ... else` | | | |
| `return`, `break`, `continue`, `throw`, `goto` | no | no | no | no | no |

Choices worth knowing:

- **Labels.** `case 1: case 2:` counts 2. One label with several values (`case 1, 2:` in
  Go, `1 | 2 =>` in Rust, `case 1 | 2:` in Python) counts 1.
- **Endless loops** count 1, although `loop {}` or `for (;;)` has no decision of its own.
  This keeps the languages alike, and matches what most tools do for `for`.
- **Exhaustive `match`.** An arm that binds everything under a name (`other => ...`) cannot
  be told from a constant by syntax in Rust, so it counts. A `match` with no `_` arm
  therefore scores one higher than the number of extra paths.
- **`assert`** is not a branch here. Optional chaining (`?.`) and default parameter values
  are not either, though a branch written inside a default value is.
- **`#if`** is not a path at run time. Both sides are visible in the source, so branches in
  both sides count.

## Cognitive complexity

The definition is G. Ann Campbell, *Cognitive Complexity: a new way of measuring
understandability*, SonarSource, version 1.7, 29 August 2023
([PDF](https://www.sonarsource.com/docs/CognitiveComplexity.pdf)). In short:

| increment | constructs |
|---|---|
| +1, and +1 more per level of nesting | `if`, ternary, `switch` / `match` / `select`, loops, `catch` / `except`, `#if` / `#ifdef` inside a function |
| +1 | `else if` / `elif`, `else`, `#elif`, `#else`, `goto`, `break` or `continue` with a label, each run of like boolean operators, being on a recursive cycle |
| no increment, but one more level of nesting | nested functions and lambdas |
| nothing | `try`, `finally`, `with`, `?`, `??`, `?.`, early `return`, plain `break` and `continue` |

Runs of operators are read left to right, looking through parentheses: `a && b && c` is 1,
`a || b && c || d` is 3, `a && !(b && c)` is 2.

A nested function counts towards the function around it, as the paper requires. When the
nested function also has a row, that row starts again from zero nesting. File totals add up
outermost functions only, plus code outside functions, so nothing is counted twice.

The two exceptions from the paper's appendix A are implemented: a JavaScript function whose
own body has no structural increment adds no nesting to the functions in it, and neither
does a Python function that holds only one nested function and `return`.

The examples printed in the paper are tests: `sumOfPrimes` (7), `getWords` (1), the three
Java examples of appendix C transcribed to C++ (19, 35, 20), and the YUI example (20).

### Interpretations and deviations

The paper leaves these open, or this tool departs from it:

1. **Recursion** is found only where syntax can resolve the call inside one file: a bare
   call to a function that has a unique name there, or a call on `self`, `this`, `Self` or a
   Go receiver. Cycles through several files, overloaded names or other objects are
   missed. The paper asks for every method in any cycle.
2. **`match` guards** and comprehensions add nothing. The paper does not mention them. The
   first is part of an arm, and the second falls under its "ignore shorthand" principle.
3. **`let ... else`** in Rust scores as an `if`.
4. **`else` on a Python loop or `try`** scores +1, as in SonarSource's own Python analyser.
5. **`#if` around a whole function** is not added to that function. The paper's example
   does add it.
6. **`&&=`, `||=`** add nothing. The paper speaks only of binary operators.
7. **Appendix A for JavaScript** says "only declarations at the top level". Like
   SonarSource's own rule, this tool tests for "no structural increment at the top level".

SonarSource's analysers also differ from the paper and from each other. At the versions
read for this project, the JavaScript rule
([S3776](https://github.com/SonarSource/SonarJS/tree/master/packages/analysis/src/jsts/rules/S3776))
does not count `||` and reports each function without the functions nested in it, and the Go
analyser gives `if err != nil { return }` no increment. This tool follows the paper in both
cases.

## What the parser cannot see

- **Macros.** Rust macro arguments (`matches!`, `tokio::select!`, `assert!`) are plain
  tokens to the grammar, so branches in them are not counted. C and C++ are parsed before
  preprocessing: macros that hide braces or keywords can confuse names or cut a function
  short.
- **Syntax errors.** The parser recovers and goes on. Affected functions have
  `parse_error: true` in JSON, and a warning gives the number of files. GNU case ranges
  (`case 1 ... 5:`) are one known cause.

# Changelog

## Unreleased

### Fixed

- `axiom` no longer crashes or runs without end on very large expressions. Deeply nested parentheses, negative signs (`-(-(...))`) or record calls, a long `x + x + ...`, or a long chain of tall rules that each use the next overflowed the stack and aborted the process, including `axiom dev`. Named values that double at each line (`b = a + a`), nested `min`/`max`/`round`/`up`, record answers passed through nested calls, and rules that use the previous rule twice grew exponentially and ran for minutes while using gigabytes of memory. Each now fails within milliseconds with a message that names the line or rule. The limits are listed under "Size limits" in `docs/writing-specs.md`: 200 levels and 390 open parentheses per expression, 65536 bytes once names, `min`, `max`, `round`, `up`, negative numbers and records passed to rules are written out, 20000 parts and 200 levels once used rules are written out in place, a chain of at most 64 rules that each use the next, at most 256 numbers in a record once records inside it are written out and records nested at most 16 deep, and a chain of at most 64 files that each name the next in a `from` line. Types where each record holds the one before twice no longer take time and memory that double at each level, and a chain of 2,000 files no longer overflows the stack. Each `->` line of a rule counts as a level, so a rule with about 200 `->` lines is now refused too. Rules within these limits build as before; a single expression of more than 199 levels, which built before, is now refused.
- In the old internal syntax (`AXIOM_LEGACY_SYNTAX=1`), a page whose components use one another several times no longer grows exponentially: a page may have at most 10000 parts once its components are written out, and at most 64 components may use one another in a chain.
- Checking a project with many rules no longer copies every earlier rule's range for each rule, which took time that grew with the square of the number of rules. Record calls are type-checked once per line instead of once per nesting level.
- In a file with `type` lines, a call left open (`q(p` with no `)`) no longer crashes `axiom`; it fails with "a `(` is not closed". Parentheses inside a text answer, such as `"a)"` or `"c\")"`, are no longer counted as open or closed. Looking up types and their values no longer scans every type, so a file with thousands of types checks in time that grows with its length.
- In a file with `type` lines, a rule that answers a record and whose name line has no `(`, such as `quote p) -> Bill`, no longer crashes `axiom`; it fails with "expected a name like `price(a, b)`", as other rules do.

### Changed

- Internal: error handling follows one pattern, written in `docs/error-handling.md` and checked by a test: errors are messages returned with `Err`, only the CLI's `main` prints them, and a panic names the assumption it guards.

## 6.1.1 - 2026-12-07

A patch release that fixes how a call to a rule from another file is inlined in the old internal syntax, and removes repeated internal code. Rules in the current syntax build and verify the same way as in 6.1.0.

### Fixed

- Calling a rule from another file in the old internal syntax (`AXIOM_LEGACY_SYNTAX=1`) now inlines the call correctly. Before, a `let` in the called rule that reused a parameter name, or a `let`/`for` name that matched a name in the caller's argument, changed the meaning of the inlined body, so valid callers failed with COUNTEREXAMPLE. A call whose called rule reads `.length` of an array parameter reported `unknown identifier` instead of the real limitation, that arrays cannot be passed between rules yet. Rules in the current syntax were not affected.

### Changed

- Internal: the code that walks rule expressions is shared instead of repeated in each pass, and repeated code in the web build and in the CLI tests moved into shared helpers (about 960 fewer lines). Builds of every example produce byte-identical output to 6.1.0.

## 6.1.0 - 2026-12-07

A minor release that adds `axiom init`, which sets up proven rules inside an app you already have, in that app's language. Projects that build today build the same way, and the language's syntax and verification results are unchanged.

### Added

- `axiom init` sets up proven rules inside an app you already have. Run it in the app's root folder: it reads the app's language from `package.json`, `Cargo.toml`, `pyproject.toml`, `setup.py`, `requirements.txt` or `go.mod`, creates a `rules/` folder with two starter rules, and prints the import line for that language (with the app's Go module path). If it finds more than one language or none, it asks you to choose with `--emit`, and it never writes into a folder that is not empty.
- `emit = "js"` (or `rust`, `python`, `go`) in `[project]` of `synthetix.toml` sets the language `axiom build` writes library files for. `--emit` on the command line still wins. Projects without the setting build as before.

### Changed

- Lean export: a rule whose answer divides by an input with at most 64 possible values (for example `people` from 1 to 50), or multiplies such an input by a non-literal value, is now proven case by case from the start instead of only after the whole proof times out. In local measurements, `leftover` in `examples/split-bill` went from 319 s to 143 s. If a case-by-case proof is not PROVED, the whole proof decides the result, as before.
- CI and the release workflow run in parallel shards with shared caches; release tests run only on tags.

### Fixed

- Lean export: in a case-by-case proof, the case where a `need` line fails could stay unproven because `simp` rewrote the goal before using the assumption. It is now closed directly (seen in `share__core` of `examples/any-length` and `split__core`).

## 6.0.5 - 2026-12-06

A patch release that removes internal code nothing used. The language's syntax and verification results, the CLI, and the npm package behave the same as in 6.0.4.

### Removed

- Internal Rust APIs that only tests called: the `synthesize_wasm` wrappers, JSON helpers on `ApplicationValue`, `EffectRequest::from_extern`, and the `VerificationResult` alias. These crates are not published, so no external code depends on them.
- The internal metrics collection for synthesis and verification (solver call counts and timings). It was used only by tests and never shown by the CLI.

## 6.0.4 - 2026-12-02

A patch release. The language syntax is unchanged, and one verifier bug is fixed.

### Fixed

- In `fn` implementations, a comparison or division with an `i32` operand whose left side is a `u32` literal (for example `5 < x` or `10 / x`, with `x: i32`) was computed as unsigned. These expressions now use signed semantics, matching the specification and the reference evaluator. A program that compares or divides an `i32` value with a literal on the left can verify differently than before.

### Changed

- The verifier's type checking and evaluation now share one typed module. Other programs keep the same results.

## 6.0.3 - 2026-12-02

A patch release that changes only the VS Code extension's display name. The CLI, the npm package, and the language's syntax and verification rules are unchanged.

### Changed

- The VS Code extension's display name is now "Tenet". The extension ID (`synthetix-lang.synthetix-vscode`) is unchanged, so existing installs keep updating.

## 6.0.2 - 2026-12-01

6.0.1 이후의 패치 릴리스입니다. 문법과 검증 규칙은 바뀌지 않았습니다.

### 보안

- 개발 서버(`axiom dev`)의 `Host` 검사를 강화했습니다. `localhost`, `127.0.0.1`, `::1`과 숫자 포트만 허용하고, 그 밖의 형식(`[localhost]`, `localhost:`, `localhost:abc`, `[::1]x` 등)은 403 을 받습니다. 대괄호는 IPv6 주소에만 씁니다.
- 정적 파일 경로에서 가운데 `.` 요소도 거부합니다(400). 6.0.1 항목에 적은 "`.` 요소 거부"가 이제 실제 동작과 맞습니다.

### 수정

- 개발 서버가 요청을 한 번의 읽기로만 받아서, 여러 조각으로 도착한 요청의 `Host` 줄을 놓치고 정상적인 로컬 요청에 403 을 보내던 문제를 고쳤습니다. 이제 헤더 끝(`\r\n\r\n`)이나 8 KB 까지 읽습니다.

### 성능

- 합성 후보 검사 경로(후보 하나를 샘플 하나에 검사하는 부분)에서 힙 할당을 0으로 줄였습니다. 배열 값은 인라인으로 저장하고, `let` 바인딩은 스택에 두고, 명세 오류는 문자열 없이 만듭니다. 결과는 같습니다. 예제 12개 프로젝트의 산출물과 단일 파일 빌드 63개가 6.0.1과 바이트 단위로 같습니다.
- 시간 제한이 있을 때도 ABI 배치를 재사용합니다. 배치는 매개변수만으로 정해지므로 결과는 같습니다.
- 8단계를 넘게 중첩된 `let` 은 여전히 힙을 씁니다.

### 테스트

- 속성 테스트를 추가했습니다. 개발 서버의 Host·경로 검사, 빌드 캐시 키, 캐시 재사용 조건을 검사합니다.
- 적대적 퍼저를 추가했습니다(`SYNTHETIX_FUZZ_SECS` 로 시간 설정, 기본 실행에서는 제외). 60초 연속 실행에서 반례가 없었습니다.
- 합성 후보 검사 경로의 힙 할당을 세는 테스트와, 8단계를 넘는 `let` 중첩 테스트를 추가했습니다.

### 공개 API (`axiom-ami`)

- `Expr::eval_checked` 와 `Trap` 을 추가했습니다. 기존 `try_eval` 의 동작과 메시지는 그대로입니다.

## 6.0.1 - 2026-12-01

6.0.0 로 배포된 CLI, npm 패키지(`synthetix-cli`), VS Code 확장(`synthetix-vscode`)의 패치 릴리스입니다. 문법과 검증 규칙은 바뀌지 않았습니다.

### 보안

- 개발 서버(`axiom dev`)는 `Host` 헤더가 `localhost`, `127.0.0.1`, `::1` 인 요청에만 응답합니다. 다른 사이트가 자기 도메인을 `127.0.0.1` 로 연결해 서버를 읽는 DNS 재연결 공격을 막습니다. 다른 `Host` 로 들어온 요청은 403 을 받습니다.
- 정적 파일 경로에서 `.` 경로 요소와 드라이브 접두사(`C:`)를 거부합니다(400). Windows 에서 드라이브 접두사가 붙은 경로는 출력 폴더를 대신해 폴더 밖 파일을 읽을 수 있었고, 기존 검사(`..` 포함 여부)는 이를 막지 못했습니다.
- 생성된 JS 런타임이 계약 이름을 찾을 때 `Object.hasOwn` 을 씁니다. 이전에는 `toString` 같은 객체 내장 속성이 계약 테이블에서 찾아졌습니다. 이제 `Missing verified contract` 오류를 냅니다.

### 수정

- 목록 규칙의 생성 Rust 코드에서 빈 루프를 내지 않습니다. 사용하지 않는 인덱스 변수 경고가 사라져, 생성 코드를 `-D warnings` 로 빌드해도 실패하지 않습니다.
- `if` 식(`ite`)을 정수 증명 경로에서 처리합니다. 이전에는 이 경로가 실패해 비트벡터 솔버로 넘어갔습니다. 증명의 건전성 조건은 그대로입니다.

### 기능

- 다른 파일의 목록 규칙을 `from` 줄로 가져와 호출할 수 있습니다. 가져온 목록 규칙을 부르는 식은 가져온 쪽 파일의 내부 구현 규칙을 부르도록 다시 쓰입니다.

### 성능

- `axiom run` 페이지 실행은 소스, 설정, 컴파일러, 의미 버전, `AXIOM_LEGACY_SYNTAX` 가 같으면 이전 빌드를 다시 쓰고 검증을 건너뜁니다.
- 규칙마다 스레드를 하나씩 만들던 증명 작업을 코어 수만큼의 작업 스레드 풀로 바꿨습니다. 규칙이 많아도 스레드 수가 코어 수를 넘지 않습니다.
- 합성기: 후보 중복 제거가 식을 복사하지 않고 해시 버킷으로 비교합니다. 샘플 검사는 직전에 후보를 떨어뜨린 샘플을 먼저 봅니다.

### 증명과 테스트

- Lean: 재귀 `fn` 의 경계 증명(`unrolled_iff`, `proofs/lean/Repeat.lean`)과 정산 거래 수 상한(최대 n−1)을 추가했습니다(`proofs/lean/Settle.lean`). `sorry` 는 없습니다.
- 테스트: 재귀 깊이 경계(16 간선 허용, 17 간선 거부), 인코더와 평가기의 무작위 일치 검사, 정수 증명 경로가 비트벡터 결과와 어긋난 UNSAT 을 내지 않는지 무작위 검사를 추가했습니다.

### 문서

- `repeat` 나 재귀 `fn` 을 다른 규칙에서 부르면 `unknown contract call` 로 빌드가 멈춘다는 제한을 명시했습니다(`docs/limitations.md`, `docs/writing-specs.md`).
- 개발 서버 `Host` 검사로 인해 `localhost`, `127.0.0.1`, `::1` 이 아닌 이름(예: hosts 파일에 직접 추가한 이름)으로 접속하면 403 을 받습니다.

# Sky 6.0.0

[Русский](#русский)

**Classic is the default.** The standard package still installs `sky-rs`. Existing MCP registrations continue to use it. [Turbo](../crates/sky-turbo/README.md) is a separate experimental CLI and MCP server. Neither engine switches to the other automatically.

## What changes for a coding agent

- A task with several write targets can now prefill a bounded subset of files. Required specifications come first. If they cannot fit, the worker can read them explicitly. Check-only inputs stay out of the preview. Reads still count against the budget.
- The brief workflow with lazy tools leaves the detailed formula examples in the compute tool. The first message retains instructions to use the original data and computed result.
- For machine-readable output, add a check such as `sky-file-check json result.json total:integer,items:array,meta:object`. This requires one object with exactly the named fields. A failed check tells the worker which fields and types to supply. Use a separate test for values and nested fields.
- The [Classic changes](CLASSIC-5.1.0.md) include retry limits, cancellation before delivery, corrected cache accounting and [telemetry recovery](TELEMETRY.md). Go source selection accepts a scoped `token.go`. Windows users can run Docker checks through a selected WSL2 distribution.

## JSON check

Use a comma-separated list of unique `name:type` pairs without spaces, up to 512 bytes. Names may contain letters, digits, underscores and hyphens. Types are `integer`, `number`, `string`, `boolean`, `array`, `object` and `null`. An integer has no fraction or exponent. The built-in parser rejects duplicate keys and trailing text. This check needs no Python installation. Classic only enforces the schema you explicitly specify in the check.

## Build and test

From this checkout with stable Rust, run

~~~sh
cargo test --locked --manifest-path crates/sky/Cargo.toml --features standalone-client
cargo build --locked --release --manifest-path crates/sky/Cargo.toml --features standalone-client --bin sky-rs
~~~

The package version is `0.1.0-beta.6.0.0`. For Turbo, use the [separate build and offline tests](../crates/sky-turbo/README.md#build-and-inspect). Credit to [tohumi](https://github.com/teo-nex/Sky/pull/103) for the original engine. [Compact E16](https://github.com/teo-nex/Sky/pull/122) adds a revised implementation. This branch also covers cancel-before-start, failed streams and wrapped JSON results.

Earlier benchmarks apply to the builds named in those reports. Measure both agents, retries, cache reads and elapsed time on identical tasks before drawing conclusions about 6.0.0. See [benchmark methodology](BENCHMARKS.md).

## Русский

**По умолчанию работает Classic.** Обычный пакет устанавливает `sky-rs`. Существующее подключение MCP продолжает работать через него. [Turbo](../crates/sky-turbo/README.md) собирается отдельно. Автоматического переключения между движками нет.

- Если файлов для правки много, Sky сначала подгружает задание, затем подходящие файлы в пределах лимита. Файлы только для проверок остаются закрытыми для воркера. Чтения учитываются в бюджете.
- В коротком режиме с отложенной загрузкой инструментов подробные примеры вычислений приходят вместе с инструментом. В первом запросе остаётся указание считать по исходным данным.
- Пример проверки ответа без Python — `sky-file-check json result.json total:integer,items:array,meta:object`. Sky проверит, что в файле ровно один объект, а поля и их типы совпадают. Лишние и повторяющиеся ключи, массив вокруг объекта и текст после ответа вызовут ошибку. Значения и вложенные поля проверяйте отдельным тестом.
- [Изменения Classic](CLASSIC-5.1.0.md#русский) охватывают повторы запросов, отмену до применения правок, учёт кеша и [восстановление телеметрии](TELEMETRY.ru.md). В список исходников Go можно включать `token.go`. На Windows можно выбрать дистрибутив WSL2 для Docker.
- В экспериментальный Turbo вошли [Compact E16](https://github.com/teo-nex/Sky/pull/122), отмена заданий до первого обращения к модели и проверка типов полей JSON. За исходный движок спасибо [tohumi](https://github.com/teo-nex/Sky/pull/103).

Команды сборки и тестирования приведены [выше](#build-and-test). Версия пакета — `0.1.0-beta.6.0.0`. Для оценки экономии на 6.0.0 нужен [свой парный прогон](BENCHMARKS.md#как-сравнить-свои-прогоны) с учётом основного агента, воркера, повторов, кеша и времени.

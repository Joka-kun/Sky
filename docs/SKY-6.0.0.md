# Sky 6.0.0

[Русский](#русский)

**Classic is the default.** The standard package still installs `sky-rs`. Existing MCP registrations continue to use it. [Turbo](../crates/sky-turbo/README.md) is a separate experimental CLI and MCP server. Neither engine switches to the other automatically.

[Download Classic and verify the checksum](sky-rs-port.md#build-and-install) · [Upgrade from 5.0.10](sky-rs-port.md#upgrade-from-5010) · [Platform checks](PLATFORMS.md)

## What changes for a coding agent

- **Sky Auto** is the default in Codex. After registration, review `sky-info-hook` in `/hooks`. The hook reminds the agent to look for concrete work as it learns about the task. The agent makes the handoff decision. Say “without Sky” to skip it. The [five skills](../README.md#five-shortcuts-for-codex) cover implementation, PR review, costs, setup and help.
- Run `sky-rs telemetry diagnose --days 7` for local failure counts by code and model attempt. [Telemetry](TELEMETRY.md) is on by default and can be disabled at install with `--no-telemetry` or later with `sky-rs telemetry off`. The new breakdown adds counters only.
- Classic keeps older tool results in the request until the context budget requires compaction. When the history fills up, it preserves more of the initial reads. This gives the provider a longer matching prefix to cache. Cache hits depend on the workload and provider.
- The worker gets more specific feedback on invalid read ranges, task definitions and repeated checks. It can recover from context overflow and see how many calls remain before starting a large batch.
- If a check tool is missing, Sky keeps the required check. If a task is cancelled, Sky checks the cancellation again before transferring files. The CLI keeps the evidence needed to inspect or undo an applied change even if writing the final response fails.

- A task with several write targets can now prefill a bounded subset of files. Required specifications come first. If they cannot fit, the worker can read them explicitly. Check-only inputs stay out of the preview. Reads still count against the budget.
- The brief workflow with lazy tools leaves the detailed formula examples in the compute tool. The first message retains instructions to use the original data and computed result.
- For machine-readable output, add a check such as `sky-file-check json result.json total:integer,items:array,meta:object`. This requires one object with exactly the named fields. A failed check tells the worker which fields and types to supply. Use a separate test for values and nested fields.
- The [Classic changes](CLASSIC-5.1.0.md) include retry limits, cancellation before delivery, corrected cache accounting and [telemetry recovery](TELEMETRY.md). Go source selection accepts a scoped `token.go`. Windows users can run Docker checks through a selected WSL2 distribution.

Thanks to [tohumi](https://github.com/teo-nex/Sky/pull/102) for the worker prefill and economy changes, [Joka-kun](https://github.com/teo-nex/Sky/pull/104) for silent check guidance and [task validation](https://github.com/teo-nex/Sky/pull/124), and [varvbudi-netizen](https://github.com/teo-nex/Sky/pull/120) for the completion guard and cache routing fixes.

## Output budget

New setups allow **24,000 output tokens**, up from 12,000. Classic applies the limit per response, including reasoning. Turbo shares it across all turns of a task and uses the lower of the task and provider limits. Longer responses can take more time and cost more. Existing configurations keep their saved limits.

For an existing Classic installation, use `sky-rs config --max-output-tokens 24000`. The [supported range](sky-rs-port.md#output-budget-and-output_limit) is 1–64,000. Antigravity controls its own limit.

## JSON check

Use a comma-separated list of unique `name:type` pairs without spaces, up to 512 bytes. Names may contain letters, digits, underscores and hyphens. Types are `integer`, `number`, `string`, `boolean`, `array`, `object` and `null`. An integer has no fraction or exponent. The built-in parser rejects duplicate keys and trailing text. This check needs no Python installation. Classic only enforces the schema you explicitly specify in the check.

## Build and test

From this checkout with stable Rust, run

~~~sh
cargo test --locked --manifest-path crates/sky/Cargo.toml --features standalone-client
cargo build --locked --release --manifest-path crates/sky/Cargo.toml --features standalone-client --bin sky-rs
~~~

The package version is `0.1.0-beta.6.0.0`. For Turbo, use the [separate build and offline tests](../crates/sky-turbo/README.md#build-and-inspect). Credit to [tohumi](https://github.com/teo-nex/Sky/pull/103) for the original engine. [Compact E16](https://github.com/teo-nex/Sky/pull/122) adds a revised implementation. Sky 6 also covers cancel-before-start, failed streams and wrapped JSON results.

Earlier benchmarks apply to the builds named in those reports. Measure both agents, retries, cache reads and elapsed time on identical tasks before drawing conclusions about 6.0.0. See [benchmark methodology](BENCHMARKS.md).

## Русский

[Установка и сверка контрольной суммы](QUICKSTART.ru.md) · [Переход с 5.0.10](QUICKSTART.ru.md#переход-с-5010) · [Проверки по платформам](PLATFORMS.md)

**По умолчанию работает Classic.** Обычный пакет устанавливает `sky-rs`. Существующее подключение MCP продолжает работать через него. [Turbo](../crates/sky-turbo/README.md) собирается отдельно. Автоматического переключения между движками нет.

- **Sky Auto** включён по умолчанию в Codex. После регистрации проверьте `sky-info-hook` в `/hooks`. Хук напоминает агенту подключать Sky по мере уточнения задачи. Решение принимает агент. Для разового отказа скажите «без Ская». Для кода, ревью PR, расчёта расходов, диагностики и справки доступны [пять навыков](../README.ru.md#пять-команд-для-codex).
- Команда `sky-rs telemetry diagnose --days 7` показывает локальные ошибки по кодам и попыткам вызова модели. [Телеметрия](TELEMETRY.ru.md) включена по умолчанию. Отключите её при установке флагом `--no-telemetry` или позже командой `sky-rs telemetry off`. Новая разбивка добавляет только счётчики.
- Classic сохраняет результаты инструментов в запросе, пока хватает контекста. При сжатии он дольше сохраняет начало истории чтений. Так провайдер может повторно использовать больше входных токенов из кеша. Доля попаданий зависит от модели и задачи.
- Воркер получает подсказки при ошибках в задании, неверных диапазонах чтения и повторных провалах проверок. Он может восстановить историю после переполнения контекста и заранее оценить, хватит ли вызовов на серию действий.
- Если инструмента для обязательной проверки нет, Sky сохраняет требование. Перед переносом правок Sky повторно проверяет отмену. Если CLI не смог вывести итог, данные о применении и откате остаются доступны.
- Если файлов для правки много, Sky сначала подгружает задание, затем подходящие файлы в пределах лимита. Файлы только для проверок остаются закрытыми для воркера. Чтения учитываются в бюджете.
- В коротком режиме с отложенной загрузкой инструментов подробные примеры вычислений приходят вместе с инструментом. В первом запросе остаётся указание считать по исходным данным.
- Пример проверки ответа без Python — `sky-file-check json result.json total:integer,items:array,meta:object`. Sky проверит, что в файле ровно один объект, а поля и их типы совпадают. Лишние и повторяющиеся ключи, массив вокруг объекта и текст после ответа вызовут ошибку. Значения и вложенные поля проверяйте отдельным тестом.
- [Изменения Classic](CLASSIC-5.1.0.md#русский) охватывают повторы запросов, отмену до применения правок, учёт кеша и [восстановление телеметрии](TELEMETRY.ru.md). В список исходников Go можно включать `token.go`. На Windows можно выбрать дистрибутив WSL2 для Docker.
- В экспериментальный Turbo вошли [Compact E16](https://github.com/teo-nex/Sky/pull/122), отмена заданий до первого обращения к модели и проверка типов полей JSON. За исходный движок спасибо [tohumi](https://github.com/teo-nex/Sky/pull/103).

**Лимит выхода для новых установок вырос с 12 000 до 24 000 токенов.** В Classic это лимит одного ответа вместе с рассуждениями. В Turbo он действует на всю задачу. Turbo выбирает меньшее из двух значений в настройках провайдера и в задании. Длинные ответы могут увеличить время и стоимость работы.

При обновлении сохраняется прежнее значение. Для установленного Classic задайте новый лимит командой `sky-rs config --max-output-tokens 24000`. Допустимый диапазон от 1 до 64 000. Antigravity управляет своим лимитом самостоятельно.

Команды сборки и тестирования приведены [выше](#build-and-test). Версия пакета — `0.1.0-beta.6.0.0`. Для оценки экономии на 6.0.0 нужен [свой парный прогон](BENCHMARKS.md#как-сравнить-свои-прогоны) с учётом основного агента, воркера, повторов, кеша и времени.

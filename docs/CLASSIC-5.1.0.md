# Sky 5.1.0 Classic

[Русский](#русский)

> Historical development snapshot. The current [Sky 6 build and installation instructions](SKY-6.0.0.md) supersede the examples below.

This branch builds the standard Sky worker and MCP server as a single **sky-rs** executable. It contains no Turbo engine. The package reports version `0.1.0-beta.5.1.0`. Keep your current installation while testing this candidate.

## Changes you can verify

- **Less repeated input.** The standalone worker can include bounded source text on the first turn. An explicit source prefix takes precedence. Files reserved for checks stay outside the model input.
- **Clearer failures.** A missing tool and a check that ran silently and failed now have different guidance. A worker cannot finish a contract with mandatory checks by calling `code_task.finish`. Repeated failing checks still stop the run.
- **Recovery under pressure.** When a long reasoning trace would overflow the context, Sky can retain a shorter suffix before admitting the next message. This does not raise turn limits or execute a partial tool call.
- **Delivery.** Cancellation, expiry and competing applies are checked before changes reach the project. A failure during import or public checks is reflected in the result. A large CLI response keeps the apply or rollback evidence.
- **Usage.** Per-turn accounting distinguishes cached input and partial usage. A background sender can collect completions during the cooldown and retry a transient delivery failure once. [Telemetry settings](TELEMETRY.md) include opt-out. The local report can recover old 4.9.2 success receipts supported by matching session events.

## Try a local build

From this checkout with stable Rust, run the following in a POSIX shell. The commands install into a fresh temporary directory without registering an MCP server. The test installation opts out of telemetry. Regular installs default to sending aggregate counters and offer an opt-out.

~~~sh
cargo build --locked --release --manifest-path crates/sky/Cargo.toml --features standalone-client --bin sky-rs
BIN="${CARGO_TARGET_DIR:-crates/sky/target}/release/sky-rs"
TEST_DIR="$(mktemp -d)" || exit 1
TEST_DIR="$(cd "$TEST_DIR" && pwd -P)" || exit 1
"$BIN" --version
"$BIN" install --prefix "$TEST_DIR/classic" --no-telemetry
"$TEST_DIR/classic/bin/sky-rs" verify
"$TEST_DIR/classic/bin/sky-rs" telemetry status
~~~

For a side-by-side upgrade, keep the old prefix. Configure and check the new installation before switching your client. Follow the [registration and rollback steps](sky-rs-port.md#upgrade-from-5010) with your actual 5.0.10 and 5.1.0 paths. A fresh Codex session loads the new registration. Check the hook in that session.

## Русский

> Архивная версия для разработки. [Сборка и установка Sky 6](SKY-6.0.0.md#русский).

Ветка собирает обычный воркер Sky и MCP-сервер в один бинарник **sky-rs** версии `0.1.0-beta.5.1.0`. Движок Turbo развивается отдельно. На время проверки сохраните текущую установку.

- **Чтение файлов.** В первом запросе воркер может получить ограниченный фрагмент исходников. Явно выбранный префикс имеет приоритет. Файлы, выданные только для проверок, остаются недоступны модели.
- **Проверки.** Sky различает отсутствие нужной команды и проверку, которая завершилась с ошибкой без вывода. Если проверка обязательна, воркер не может обойти её командой завершения задачи.
- **Длинные задачи.** Если история перестаёт помещаться в контекст, Sky может сократить сохранённые рассуждения. Лимит шагов остаётся прежним. Незавершённые вызовы инструментов не исполняются.
- **Применение.** Перед записью Sky проверяет отмену, срок действия задания и параллельное применение. При сбое импорта или обязательных проверок пользователь увидит ошибку. Даже при длинном ответе CLI сохраняются сведения о применении и откате.
- **Статистика.** Счётчики учитывают кеш по каждому ходу. Фоновая отправка захватывает задачи, завершившиеся во время паузы. При временной сетевой ошибке возможен один повтор. [Как отключить передачу](TELEMETRY.ru.md). Старые успешные запуски 4.9.2 восстанавливаются локально при наличии подтверждающих событий.

[Команды выше](#try-a-local-build) собирают кандидат в отдельной временной папке без регистрации в Codex. В тестовом примере отправка телеметрии отключена. При обычной установке она включена по умолчанию, от неё можно отказаться. Для переключения и отката используйте [инструкцию](QUICKSTART.ru.md#переход-с-5010) с фактическими путями старой 5.0.10 и новой 5.1.0. После регистрации откройте новый сеанс Codex и проверьте хук.

# SBIS-service v0.5.3 — cl-bunny + CL-ZIP + XMLS

Основа: sbis-service v0.5.2-unzip-all. Для совместной работы обновите ollama-service до v0.5.3 (архив прилагается отдельно). Bitrix-service, очереди, протокол Protobuf и PostgreSQL не меняются.

Сохраните свои config.lisp и .env перед заменой. В локальном config.lisp удалите определения `*ollama-model*` и `*zip-charset*`. Остальные параметры, пароли и профили сохраните. Новый config.lisp содержит только примеры секретов, не реальные пароли. Параметр `*ai-policy*` управляет допуском распознанных счетов к созданию карточек, а не моделью/режимом OCR; он сохранён. Режимы :offline/:integration — режимы тестирования сервиса, не модели.

ZIP: восстановлены unzip-cp866 и unzip-all на базе ранее сохранённого sbis-unzip-correct.lisp. Используется ASDF-система zip, как в прежней реализации. Имена читаются из исходных байтов локального заголовка; флаг 11 определяет UTF-8, иначе CP866. `unzip-all` с T распаковывает каждый архив в отдельную папку, а для конвейера выбранный GUID обрабатывается через ту же функцию без записи промежуточных файлов. Libarchive и libxml2 не используются. Сохранены ограничения 32 MiB на архив, 7 MiB на обрабатываемое вложение и 128 MiB на общий распакованный размер. Никаких Python и внешних unzip.

Вызовы из lisp/:

```bash
./run.sh --eval '(sbis-service:test-rabbit)'
./run.sh --eval '(sbis-service:run-tests)'
./run.sh --eval '(sbis-service:demo-invoice "a29e1835-f06d-48a6-aabc-cc59c92ba1eb" :mode :offline)'
./run.sh --eval '(sbis-service:demo-invoice "a29e1835-f06d-48a6-aabc-cc59c92ba1eb" :mode :integration)'
```

Для явной распаковки всех ZIP на диск (не требуется для demo или pilot):
`./run.sh --eval '(sbis-service:unzip-all sbis-config:*demo-inbox-directory* t)'`

AiRequest больше не заполняет поле 2 (model); новый Rust игнорирует старое поле и выбирает модель из своего .env. Старые запросы Protobuf остаются читаемыми. Архив содержит тестовые fixtures, включая CP866. Сборка SBCL и сквозной тест требуют проверки на целевой машине. В окружении подготовки SBCL отсутствует; выполнены статическая проверка изменённых файлов и сверка наличия/кодировок 38 контрольных XML в dump12.zip. Тесты XMLS добавлены, но здесь не выполнялись.

## XMLS вместо libxml2

В WSL2 установите исходники в существующее дерево ASDF:

```bash
mkdir -p ~/common-lisp
if [ ! -d ~/common-lisp/xmls ]; then
  git clone https://github.com/rpgoldman/xmls.git ~/common-lisp/xmls
fi
cd ~/clserv/sbis-cl/lisp
./run.sh --eval '(sbis-service:test-xml-parser)'
./run.sh --eval '(sbis-service:run-tests)'
./run.sh --eval '(sbis-service:test-xml-reference)'
```

`dependencies.lisp` загружает `xmls` через ASDF; `xmls/octets` не требуется: входные байты декодируются Babel (UTF-8, BOM UTF-8, Windows-1251/CP1251, ASCII). Прямой вызов CFFI/libxml2 удалён. `native.lisp` заменён на `xml.lisp`, `run.sh` обновлён. Все прежние пути реквизитов и четыре формата сохранены в `invoice-xml.lisp`, без интерпретатора XPath. DTD и объявления сущностей запрещены, UTF-16/32 не поддерживаются, сохраняется лимит размера, добавлен предел вложенности. XMLS — невалидирующий парсер, не заменяет XSD-валидацию.

Обновлять только файлы `dependencies.lisp`, `package.lisp`, `xml.lisp`, `invoice-xml.lisp`, `run.sh`, `build.lisp`, `tests.lisp`, `README-bunny.md`; при необходимости скопировать каталог `tests/` в корень репозитория. Старый `native.lisp` можно удалить, он не загружается. Локальный `config.lisp`, `spool1134/`, исходные архивы и настройки RabbitMQ не перезаписывать. `extractor.lisp` и все остальные модули в архиве идентичны v0.5.2-unzip-all.

`test-xml-reference` сравнивает номер, дату, сумму в копейках, оба ИНН и формат 38 XML из локального дампа с `tests/dump12-reference.json`. Тест не использует Битрикс, RabbitMQ, Ollama и spool. Для другого пути передайте `:root "/путь/к/дампу/"`.

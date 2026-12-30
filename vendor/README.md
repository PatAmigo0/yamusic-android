# Slint 1.19.1 с выделяемым текстом

`i-slint-core`, `i-slint-compiler` и `i-slint-renderer-skia` 1.19.1 с crates.io, подключены через `[patch.crates-io]` в `Cargo.toml` и `android/Cargo.toml`. Все отличия от оригинала — в `slint-1.19.1.patch`.

В Slint мышью выделяется только `StyledText`, но у него нет веса шрифта, многоточия и обычного клика, без которых не повторить вёрстку оригинала. Патч добавляет `StyledText`:

- `font-weight`, `letter-spacing`, `overflow`, `wrap` — как у `Text` (`wrap` по умолчанию `word-wrap`, как раньше);
- `clicked()` — клик без протяжки вне ссылки, с ним над текстом курсор-указатель;
- `has-hover`;
- некликабельный текст без протяжки пропускает движение мыши к `TouchArea` под ним, а не левые кнопки — всегда.

Компилятор неявно превращает `string` в `styled-text` как простой текст, без разметки.

В интерфейсе это компонент `Label` из `ui/widgets.slint`.

В `i-slint-renderer-skia` кадр без изменений отдаётся целиком, а не с пустой областью damage: на Wayland KWin не забирает такой буфер и не отпускает предыдущий, softbuffer ждёт его бесконечно, и окно перестаёт отвечать.

Там же скруглённая обрезка (`clip` с `border-radius`) при отрисовке процессором: внутри сглаженной обрезки Skia смешивает всё построчно, обложки рисовались в несколько раз медленнее. Содержимое рисуется в прямоугольной, а пиксели уголков запоминаются до него и возвращаются после. А на Windows кадр без изменений не отдаётся вовсе.

В `i-slint-core` (`items/input_items.rs` и `input.rs`) `SwipeGestureHandler` больше не задерживает `Pressed` на 100 мс, когда ни одно направление свайпа в точке касания не включено, и сразу передаёт жест дочернему `Flickable`/`ListView`, если палец движется в необрабатываемом направлении: иначе быстрый слайд на Android съедался и скролл работал только после паузы.

Там же в `input.rs` отмена одиночного касания (`TouchPhase::Cancelled`, на Android это системный `ACTION_CANCEL`) больше не испускает `MouseEvent::Released` перед `MouseEvent::Exit`, а `MouseEvent::Exit` сбрасывает отложенный `Pressed` вместо его повтора по таймеру: системный жест не превращается в клик под пальцем.

При потере поверхности (`i-slint-renderer-skia/lib.rs`, на Android это любое сворачивание) кэш раскладки текста отдаёт только разобранный текст, а записи оставляет. Без записей вёрстка не узнаёт о смене текста, и новая надпись обрезается по ширине прежней.

Там же приложение может рисовать под интерфейсом и не платить за это полной перерисовкой: `set_underlay_query` спрашивает, что изменилось, `underlay_region` говорит, какие части окна закрасить. Прозрачный фон окна под такой картинкой никто не чистит. Поиск изменений и рисование пропускают ветки, где ничего не менялось (`Branch` в `i-slint-core/partial_renderer.rs`). `set_whole_frames` выключает перерисовку по частям. `DiscardableImage` в `i-slint-core/graphics/image` отдаёт пиксели видеочипу и делает их заново, если текстура потеряна. Возраст буфера спрашивается у EGL напрямую: glutin признаёт только `EGL_EXT_buffer_age`, а у части драйверов Mali есть лишь `EGL_KHR_partial_update`. Кэш видеопамяти ограничен 64 МБ, текстура букв 2 МБ, слои без дела уходят через 10 секунд.

Новые элементы ищутся, только когда изменилось что-то из прочитанного прошлым поиском (`instantiate_if_dirty` в `i-slint-core/window.rs`), в оригинале дерево обходится каждый кадр. Сборка с `debug_assertions` проверяет каждый пропуск настоящим обходом. Сплошной цвет кладётся в саму кисть, а не шейдером. Растры SVG делятся через `texture_cache` по размеру, а сплошная перекраска `colorize` идёт через `color_filters::blend(SrcIn)` без внеэкранной поверхности на каждый элемент.

Узлы зависимостей свойств в `i-slint-core/properties.rs` берутся из своего пула в одном общем TLS с `current_binding` за один поиск вместо двух и освобождаются списком за один вход в TLS. На каждое чтение свойства нужен узел, а следующий кадр освобождает их все. Обход дерева в `partial_renderer.rs` и `item_rendering.rs` передаёт заёмный `ItemRc` без атомарного счётчика ссылок, а `cached_image.rs` проверяет непрозрачность по 64-битным парам пикселей. Списки глифов в `i-slint-renderer-skia/itemrenderer.rs` тоже одни на все надписи.

Кэши `ItemCache`, `TextureCache` и `FontCache` переведены на быстрый integer-хэшер без клонирования `Arc` при попадании в шрифт, а `SkiaItemRenderer` ведёт 2D-матрицу устройства в Rust. Отладочная сборка сверяет матрицу со Skia на каждом вызове. `OpenGLSurface` кэширует указатель `eglSwapBuffersWithDamage` и держит прямоугольники damage на стеке, `timers.rs` и `repeater.rs` переиспользуют внутренние буферы. `DiscardableImage` идёт через `TextureCache` и на CPU, и на GL с защитой от вытеснения текстур текущего кадра, `take_snapshot` рисуется изолированно без записи в общий `image_cache` и без сбивания частичного состояния, а `free_gpu_resources` и `clear_surface` сначала активируют контекст или делают `abandon`.

В 15-м круге в `i-slint-core` и `i-slint-renderer-skia` добавлены снимки списков в `RepeaterInner`/`ConditionalInner` без атомиков на обходе, счётчик поколений и unwind-guard в `timers.rs`, безопасный пересчёт `GROUP` в `StyledTextItem::select_to`, встраиваемый быстрый выход `PropertyHandle::update` и пропуск TLS через `BINDINGS_EVALUATING`, передача кисти текста по ссылке без копий `SkPaint`, перенос `GLYPHS` из TLS в рендерер, атомики вместо TLS для `ITEM_TREES` и бюджета `TextureCache`, чтение `scale_factor` и `window.size()` один раз на кадр и аналитический расчёт `combine_clip` со сверкой в `debug_assertions`.

В `i-slint-core` (`items/flickable.rs` и `input.rs`) одноосный `Flickable` требует преобладания движения по своей оси (`dx >= dy` или `dy >= dx`) и сразу уступает отложенный `Pressed` дочерней перпендикулярной ленте при поперечном свайпе, не перехватывая жест до отпускания пальца: горизонтальные карусели внутри вертикального `ListView` больше не смещают страницу вверх или вниз.

В 16-м круге в `i-slint-core`, `i-slint-compiler` и `i-slint-renderer-skia` закрыли баги и срезали затраты на кадр. Снимок `take_snapshot` рисуется через изолированные временные кэши без касания GPU-кэшей окна и читает только готовые пиксели `DiscardableImage::cached_pixels`, не запуская синхронный `Maker` в потоке интерфейса. При смене поверхности `set_surface` и `set_window_adapter` переводят или сбрасывают старый контекст до чистки кэшей. `ActivationGuard` в `timers.rs` освобождает слот текущего таймера при панике, а тестовый `as_skia_image` обновлён до 8 аргументов.

На ARM64 проверка `BINDINGS_EVALUATING == 0` встроена прямо в `register_as_dependency_to_current_binding`, а градиенты до 8 стопов собираются на стеке через `with_stops` и `brush_to_paint_into` без аллокаций и копий `SkPaint`. Сгенерированные компоненты кэшируют `self_origin` для `visit_children_item`. В `i-slint-core/Cargo.toml` у зависимости `image` снята неиспользуемая фича `jpeg`.

В 17-м круге починили немедленную уступку поперечного свайпа во `Flickable` через `take_cross_axis_yield`, убрали обрыв вложенного свайпа при выходе пальца за границы родителя. Снимок `take_snapshot` подхватывает уже загруженные текстуры `DiscardableImage` через read-only `peek_discardable` на GPU и восстанавливает пиксели загруженных обложек на CPU, не трогая `TextureCache`. В `timers.rs` деактивация пустого колбэка при панике работает и после `restart()`, в `itemrenderer.rs` `draw_path` пропускает `PathEffect::dash` при пустом массиве и держит до 8 штрихов на стеке. Для экономии `.text` вынесены из инлайна `PropertyHandle::drop` и `register_as_dependency_to_current_binding`, а у `resvg` в `i-slint-core/Cargo.toml` сняты `raster-images`, `text` и `i-slint-common/svg-text` вместе с переходом `svg.rs` на `usvg::Options::default()`.

В 18-м круге оси прокрутки `Flickable` снова читаются на каждом `Moved`: пока палец на экране, список может догрузиться или сократиться. `DiscardableImage` считает текстуры по окнам (`add_upload`, `remove_upload`), и очистка одного окна не прячет обложку в другом. Снимку пиксели отдаёт `snapshot_pixels`: и загруженной обложке, и той, что ушла в `image_cache` с градиентной окраской, `NineSlice` или `AnimatedImage`. Фильтры сплошной окраски живут в `tints.rs`, 16 последних цветов на рендерер, а `draw_path` с `viewBox` и сплошной заливкой кладёт цвет в кисть без шейдера.

При обновлении Slint: скачать новые `i-slint-core`, `i-slint-compiler` и `i-slint-renderer-skia`, положить сюда и применить патч из этой папки:

```sh
patch -p0 < slint-1.19.1.patch
```

# zune-jpeg 0.5.15 с битами в регистрах и NEON IDCT

Разбирает JPEG напрямую из `crates/core/src/data/images.rs`. В `zune-jpeg-0.5.15.patch` лежат правки декодера: `decode_mcu_block` работает с копией `BitStream` в регистрах, холодный добор `0xFF` и маркеров вынесен в свободную функцию `#[cold] #[inline(never)] fn refill_slow` с передачей `SlowBits` по значению, а `decode_into` и `decode_headers` проверяют `headers_decoded` до входа в `decode_headers_internal`. Таблица `UN_ZIGZAG` хранится в `[u8; 80]`, ошибки потока заменены на статические без `alloc::format`, `idct_neon` выносит проверку границ выходного буфера за цикл строк, разреженные блоки на ARM64 идут через `idct_neon_4x4`. Функция `color_convert_ycbcr` на ARM64 вызывает `ycbcr_to_rgb_neon` напрямую без косвенного `blr` и пропускает 16-пиксельный хвост при `width % 16 == 0`, а `inner_decode_mcu_width` в `mcu.rs` обнуляет 64 коэффициента фиксированным NEON `zero_block` без `memset@plt`. Пиксели совпадают до бита, замеры в [performance.md](../docs/performance.md).

При обновлении: положить новую версию сюда, `patch -p0 < zune-jpeg-0.5.15.patch`.

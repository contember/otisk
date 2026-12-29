# Czech diagnostic bundle for otisk.
#
# Mirrors `en.ftl` 1:1: same message ids, same `{$arg}` placeholders.
# People read these in an app, so a translation should read like a professional in-app message, not a literal MT pass.

parse-html = Chyba parseru HTML na pozici {$offset}: {$reason}.
parse-css = Chyba parseru CSS v pravidle {$rule}: {$reason}.
unknown-property = Neznámá CSS vlastnost „{$name}“ — deklarace byla ignorována.
font-not-found = Písmo „{$family}“ nebylo nalezeno přes asset resolver; používám záložní „{$fallback}“.
font-fs-type-restricted = Písmo „{$family}“ má OS/2.fsType=2 (Restricted License) a nelze ho vložit.
resource-limit-exceeded = Překročen limit zdrojů „{$limit}“: {$detail}.
invalid-color = Neplatná hodnota barvy „{$value}“ pro vlastnost „{$property}“.
percent-against-indefinite = Procentuální hodnotu „{$property}“ nelze vyřešit vůči neurčitému obsahujícímu bloku.
overflow-truncated = {$count} fragmentů bylo zahozeno za spodním okrajem stránky.
empty-document = Dokument neobsahuje žádný renderovatelný obsah; výstupem je prázdná stránka.
image-load-failed = Obrázek „{$url}“ nelze načíst: {$reason}.
svg-parse-error = SVG „{$url}“ se nepodařilo načíst: {$reason}.
svg-font-load-error = SVG písmo „{$family}“ nebylo nalezeno v databázi písem; usvg použilo záložní řez.
svg-cmyk-color-dropped = SVG „{$url}“ použilo barvu, kterou engine zatím neumí zachovat (device-cmyk / color()); {$reason}.
target-counter-target-not-found = Cíl odkazu target-counter s id „{$id}“ nebyl nalezen; folio se vykreslí jako 0.
nested-table-in-inline-block = {$count} tabulek vnořených do inline-blocku bylo vypuštěno; vnitřek inline-blocku zatím podporuje pouze řádkový obsah.
percent-edge-unsupported-context = {$count} boxů deklarovalo procentní margin/padding v kontextu inline, inline-blocku nebo uvnitř tabulky; procentní strana se vyhodnotila jako 0 (procentní okraje fungují jen na blokových boxech).
image-gray-profile-dropped = Obrázek „{$url}“ obsahuje šedý ICC profil bez čitelné tónové křivky; vzorky byly označeny jako sRGB bez TRC konverze.
calc-unsupported-property = calc() u vlastnosti „{$name}“ není podporováno — deklarace byla ignorována.
font-fallback-exhausted = Řetězec záložních písem vyčerpán pro U+{$codepoint} {$char} v písmu „{$font}“; výsledné PDF pro něj vykreslí .notdef tofu.
ttc-face-index-defaulted = Písmo „{$family}“ je kolekce o {$count} řezech, ale nebyl zadán #index; používám řez 0 — pro výběr jiného připojte k url() fragment #index.
color-profile-load-failed = Barevný profil „--{$name}“ (src {$src}) se nepodařilo načíst: {$reason}; pojmenovaný profil není k dispozici a color(--{$name} …) použije záložní barvu.
shadow-raster-limit-exceeded = Rozmazaný box-shadow byl vynechán: rastrová bitmapa by měla {$width}×{$height} px a překročila by limit {$max} px na osu; stín se nevykreslí.
preflight-findings = Vlastní preflight {$profile} našel {$count} chybných pravidel ve vygenerovaném souboru: {$rules}.
justification-fallback = Odstavec „{$excerpt}“ nelze zalomit v rámci tolerance zarovnání do bloku ({$mode}); mezislovní mezery byly omezeny na povolené pásmo, a proto dotčený řádek nedosáhne k okraji sazby.
baseline-grid-page-shift = Strana {$page}: horní okraj @page se od základního @page liší o {$declared} pt, což není celý násobek kroku účaří {$step} pt; strana byla proto posunuta o {$applied} pt, aby zůstala v soutisku účaří s protilehlou stranou.
font-dir-file-skipped = Soubor s písmem „{$path}“ v registrovaném adresáři písem byl vynechán: {$reason}. Neposkytl žádnou rodinu, takže text, který ho očekával, je vysazen jiným řezem.
font-dir-no-families = Adresář písem „{$dir}“ neposkytl žádnou rodinu: ani jeden z {$count} nalezených souborů s písmem nešlo zaregistrovat ({$detail}). Celá sazba tohoto dokumentu je proto vysazena záložním řezem.
mask-declaration-ignored = Tato maska CSS není implementována: {$properties} na prvku „{$element}“ prošlo kaskádou a bylo zahozeno, prvek se proto vykreslí bez masky a vše, co měla maska odříznout, zůstane na stránce. Engine vykresluje každý zdroj, pro který má model — rastrový „url(...)“, CSS přechod, SVG použité jako obrázek i prvek <mask> odkazovaný přes „url(#m)“ ve stejném dokumentu — v libovolně hlubokém zásobníku, při libovolném „mask-mode“, libovolném operátoru „mask-composite“ i libovolném boxu „mask-clip“. Zbývá jen produkce <image>, pro kterou model nemá (image-set(), cross-fade(), element()), a vrstva bez vlastního zdroje; zásobník platí jako celek, takže jediná taková vrstva zruší masku celého prvku. Dejte každé vrstvě zdroj, který engine umí, nebo masku zapečte přímo do podkladu — alfa kanál do PNG / WebP, nebo zjednodušte maskovanou kresbu ve zdrojovém souboru.
mask-source-uniformly-opaque = Maska CSS na prvku „{$element}“ nic neodebírá: při mask-mode: {$mode} čte engine kanál {$channel} zdroje „{$source}“ a ten je na každém pixelu plně krycí, takže vlastní tvar kresby masky se ignoruje a ořízne jen její umístěný obdélník. Výchozí hodnota match-source čte u rastrového obrázku alfu, nikdy jas — plně krycí černobílé PNG proto nic neudělá ani zde, ani v žádném prohlížeči. Použijte mask-mode: luminance, má-li rozhodovat světlost kresby, nebo dodejte zdroj, jehož alfa kanál nese tvar.
pdf-image-rejected = Zdroj „<img src=…pdf>“ byl odmítnut, obrázek se zahazuje a stránka se vykreslí bez něj: {$reason}. Engine PDF číst umí — stránku umísťuje vektorově, zkopíruje ji do výstupu jako Form XObject místo rastrování, což je to, co zachová CMYK a přímé barvy z manuálu značky — ale jen tehdy, když výsledek může dál deklarovat profil ISO, ke kterému se soubor hlásí. Fonty, barevné prostory a průhlednost umístěné stránky se stanou fonty, prostory a průhledností výstupu, a vlastní preflight enginu je bajtová kontrola, která dovnitř zdrojů XObjectu nevidí — dál by tedy nekonformní zdroj nic nezachytilo. Odmítnout obrázek je poctivé selhání; vydat soubor, který se hlásí k PDF/X-4 a není to pravda, není.
stylesheet-link-ignored = Dokument odkazuje na stylopis (`{$href}`), který se nenačítá. Render čte prvky `<style>` v dokumentu a argument `css`; obsah tohoto stylopisu předejte tam, pokud už předaný není.
named-page-content-overflow = Strana {$page}{$name}: text přesahuje vlastní velikost strany a je oříznutý. Dokument s pojmenovanými stranami se sází ve velikosti své největší pojmenované strany; dejte této straně obsah, který se na ni vejde.
filter-blur-not-rasterised = Strana {$page}: filter: blur({$radius}pt) prvku je v PDF nakreslený ostře, protože tento build ho neumí převést na obrázek (chybí funkce raster-preview), nebo by obrázek přesáhl limit {$max} px.

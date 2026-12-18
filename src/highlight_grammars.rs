//! Additional bundled Sublime Syntax (TextMate-family) grammars loaded on top
//! of `syntect`'s defaults so modern languages and config formats highlight
//! properly with zero external downloads.

pub const EXTRA_GRAMMARS: &[(&str, &str)] = &[
    ("TypeScript", TYPESCRIPT_SYNTAX),
    ("TSX", TSX_SYNTAX),
    ("TOML", TOML_SYNTAX),
    ("Dockerfile", DOCKERFILE_SYNTAX),
    ("Vue", VUE_SYNTAX),
    ("Svelte", SVELTE_SYNTAX),
    ("Astro", ASTRO_SYNTAX),
    ("Kotlin", KOTLIN_SYNTAX),
    ("Zig", ZIG_SYNTAX),
    ("Terraform", HCL_SYNTAX),
    ("PowerShell", POWERSHELL_SYNTAX),
    ("Fish", FISH_SYNTAX),
    ("GraphQL", GRAPHQL_SYNTAX),
    ("SCSS", SCSS_SYNTAX),
    ("WGSL", WGSL_SYNTAX),
    ("Protobuf", PROTOBUF_SYNTAX),
    ("Nix", NIX_SYNTAX),
    ("Prisma", PRISMA_SYNTAX),
    ("Dart", DART_SYNTAX),
    ("Swift", SWIFT_SYNTAX),
    ("Elixir", ELIXIR_SYNTAX),
    ("INI / Dotenv", INI_DOTENV_SYNTAX),
    ("CMake", CMAKE_SYNTAX),
    ("Justfile", JUSTFILE_SYNTAX),
];

const TYPESCRIPT_SYNTAX: &str = r#"%YAML 1.2
---
name: TypeScript
file_extensions: [ts, mts, cts]
scope: source.ts
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.ts
    - match: '/\*'
      scope: comment.block.ts
      push: block_comment
    - match: '`'
      scope: string.template.ts
      push: template_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.ts
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.ts
    - match: '@[A-Za-z_$][A-Za-z0-9_$.]*'
      scope: meta.annotation.ts
    - match: '\b(import|export|from|default|as|satisfies|return|if|else|switch|case|break|continue|for|while|do|try|catch|finally|throw|await|yield|of|in|new|delete|typeof|instanceof|void|keyof|infer|is)\b'
      scope: keyword.control.ts
    - match: '\b(const|let|var|function|async|class|extends|implements|interface|type|enum|namespace|module|declare|abstract|public|private|protected|readonly|static|override|get|set|constructor)\b'
      scope: storage.type.ts
    - match: '\b(string|number|boolean|any|unknown|never|object|symbol|bigint|void|undefined|null|Record|Partial|Required|Readonly|Pick|Omit|Promise|Array|Map|Set|ReadonlyArray)\b'
      scope: support.type.ts
    - match: '\b(true|false|null|undefined|NaN|Infinity|this|super)\b'
      scope: constant.language.ts
    - match: '\b0[xXbBoO][0-9A-Fa-f_]+n?\b|\b\d[\d_]*(\.[\d_]+)?([eE][+-]?\d+)?n?\b'
      scope: constant.numeric.ts
    - match: '\b([A-Za-z_$][A-Za-z0-9_$]*)\s*(?=<[^>]+>\s*\(|\()'
      captures:
        1: entity.name.function.ts
    - match: '\b([A-Z][A-Za-z0-9_$]*)\b'
      scope: entity.name.type.ts
  block_comment:
    - meta_scope: comment.block.ts
    - match: '\*/'
      pop: true
  template_string:
    - meta_scope: string.template.ts
    - match: '\\.'
      scope: constant.character.escape.ts
    - match: '\$\{'
      scope: punctuation.section.interpolation.ts
      push: template_expr
    - match: '`'
      pop: true
  template_expr:
    - match: '\}'
      scope: punctuation.section.interpolation.ts
      pop: true
    - include: main
"#;

const TSX_SYNTAX: &str = r#"%YAML 1.2
---
name: TSX
file_extensions: [tsx, jsx]
scope: source.tsx
contexts:
  main:
    - match: '</\s*([A-Za-z_$][A-Za-z0-9_$.-]*)\s*>'
      captures:
        1: entity.name.tag.tsx
    - match: '<\s*([A-Z][A-Za-z0-9_$.]*)(?=[\s/>])'
      captures:
        1: entity.name.type.tsx
    - match: '<\s*([a-z][A-Za-z0-9_-]*)(?=[\s/>])'
      captures:
        1: entity.name.tag.tsx
    - match: '/>|<>|</>'
      scope: punctuation.definition.tag.tsx
    - match: '\b([A-Za-z_][A-Za-z0-9_-]*)\s*(?==(?!=))'
      captures:
        1: entity.other.attribute-name.tsx
    - match: '//.*$'
      scope: comment.line.double-slash.tsx
    - match: '/\*'
      scope: comment.block.tsx
      push: block_comment
    - match: '`'
      scope: string.template.tsx
      push: template_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.tsx
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.tsx
    - match: '\b(import|export|from|default|as|satisfies|return|if|else|switch|case|break|continue|for|while|do|try|catch|finally|throw|await|yield|of|in|new|delete|typeof|instanceof|void|keyof|infer|is)\b'
      scope: keyword.control.tsx
    - match: '\b(const|let|var|function|async|class|extends|implements|interface|type|enum|namespace|declare|abstract|public|private|protected|readonly|static)\b'
      scope: storage.type.tsx
    - match: '\b(string|number|boolean|any|unknown|never|object|symbol|bigint|React|FC|ReactNode|JSX)\b'
      scope: support.type.tsx
    - match: '\b(true|false|null|undefined|this|super)\b'
      scope: constant.language.tsx
    - match: '\b0[xXbBoO][0-9A-Fa-f_]+n?\b|\b\d[\d_]*(\.[\d_]+)?([eE][+-]?\d+)?n?\b'
      scope: constant.numeric.tsx
    - match: '\b([A-Za-z_$][A-Za-z0-9_$]*)\s*(?=\()'
      captures:
        1: entity.name.function.tsx
  block_comment:
    - meta_scope: comment.block.tsx
    - match: '\*/'
      pop: true
  template_string:
    - meta_scope: string.template.tsx
    - match: '\\.'
      scope: constant.character.escape.tsx
    - match: '`'
      pop: true
"#;

const TOML_SYNTAX: &str = r#"%YAML 1.2
---
name: TOML
file_extensions: [toml]
scope: source.toml
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.toml
    - match: '^\s*(\[\[[^\]]+\]\]|\[[^\]]+\])'
      captures:
        1: entity.name.section.toml
    - match: '"""'
      scope: string.quoted.triple.toml
      push: multiline_basic
    - match: "'''"
      scope: string.quoted.triple.toml
      push: multiline_literal
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.toml
    - match: "'[^']*'"
      scope: string.quoted.single.toml
    - match: '^\s*([A-Za-z0-9_.-]+)\s*(?==)'
      captures:
        1: variable.other.key.toml
    - match: '\b(true|false)\b'
      scope: constant.language.boolean.toml
    - match: '\b\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})?)?\b'
      scope: constant.numeric.datetime.toml
    - match: '[+-]?\b(0x[0-9A-Fa-f_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(\.[\d_]+)?([eE][+-]?\d+)?|inf|nan)\b'
      scope: constant.numeric.toml
  multiline_basic:
    - meta_scope: string.quoted.triple.toml
    - match: '\\.'
      scope: constant.character.escape.toml
    - match: '"""'
      pop: true
  multiline_literal:
    - meta_scope: string.quoted.triple.toml
    - match: "'''"
      pop: true
"#;

const DOCKERFILE_SYNTAX: &str = r#"%YAML 1.2
---
name: Dockerfile
file_extensions: [dockerfile, Containerfile]
scope: source.dockerfile
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.dockerfile
    - match: '^\s*(?i)(FROM|RUN|CMD|LABEL|MAINTAINER|EXPOSE|ENV|ADD|COPY|ENTRYPOINT|VOLUME|USER|WORKDIR|ARG|ONBUILD|STOPSIGNAL|HEALTHCHECK|SHELL)\b'
      captures:
        1: keyword.control.dockerfile
    - match: '\b(?i)(AS)\b'
      scope: keyword.operator.dockerfile
    - match: '--[a-zA-Z0-9_-]+=?'
      scope: entity.other.attribute-name.dockerfile
    - match: '\$\{?[A-Za-z_][A-Za-z0-9_]*\}?'
      scope: variable.other.dockerfile
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.dockerfile
    - match: "'[^']*'"
      scope: string.quoted.single.dockerfile
    - match: '\b\d+\b'
      scope: constant.numeric.dockerfile
"#;

const VUE_SYNTAX: &str = r#"%YAML 1.2
---
name: Vue
file_extensions: [vue]
scope: text.html.vue
contexts:
  main:
    - match: '<!--'
      scope: comment.block.html.vue
      push: html_comment
    - match: '//.*$'
      scope: comment.line.double-slash.vue
    - match: '\{\{|\}\}'
      scope: punctuation.section.interpolation.vue
    - match: '(v-[a-z0-9:.-]+|@[a-z0-9:.-]+|:[a-z0-9:.-]+|#[a-z0-9:.-]+)'
      scope: keyword.control.directive.vue
    - match: '</?\s*([A-Za-z][A-Za-z0-9_-]*)'
      captures:
        1: entity.name.tag.vue
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.vue
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.vue
    - match: '\b(import|export|from|default|const|let|var|function|async|await|return|if|else|for|of|in|ref|reactive|computed|watch|defineProps|defineEmits|onMounted)\b'
      scope: keyword.control.vue
    - match: '\b(true|false|null|undefined)\b'
      scope: constant.language.vue
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.vue
  html_comment:
    - meta_scope: comment.block.html.vue
    - match: '-->'
      pop: true
"#;

const SVELTE_SYNTAX: &str = r#"%YAML 1.2
---
name: Svelte
file_extensions: [svelte]
scope: text.html.svelte
contexts:
  main:
    - match: '<!--'
      scope: comment.block.html.svelte
      push: html_comment
    - match: '//.*$'
      scope: comment.line.double-slash.svelte
    - match: '\{[#:/@](if|else|each|await|then|catch|key|snippet|render|html|const|debug)\b'
      scope: keyword.control.svelte
    - match: '(on:[a-z]+|bind:[a-z]+|use:[a-z]+|transition:[a-z]+|in:[a-z]+|out:[a-z]+|class:[a-z0-9_-]+)'
      scope: entity.other.attribute-name.svelte
    - match: '</?\s*([A-Za-z][A-Za-z0-9_:-]*)'
      captures:
        1: entity.name.tag.svelte
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.svelte
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.svelte
    - match: '\$(state|derived|effect|props|bindable)\b'
      scope: support.function.svelte
    - match: '\b(import|export|from|const|let|var|function|async|await|return|if|else|for|of|in)\b'
      scope: keyword.control.svelte
    - match: '\b(true|false|null|undefined)\b'
      scope: constant.language.svelte
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.svelte
  html_comment:
    - meta_scope: comment.block.html.svelte
    - match: '-->'
      pop: true
"#;

const ASTRO_SYNTAX: &str = r#"%YAML 1.2
---
name: Astro
file_extensions: [astro]
scope: text.html.astro
contexts:
  main:
    - match: '^---\s*$'
      scope: punctuation.section.frontmatter.astro
    - match: '<!--'
      scope: comment.block.html.astro
      push: html_comment
    - match: '//.*$'
      scope: comment.line.double-slash.astro
    - match: '</?\s*([A-Za-z][A-Za-z0-9_.:-]*)'
      captures:
        1: entity.name.tag.astro
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.astro
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.astro
    - match: '\b(import|export|from|const|let|var|interface|type|function|async|await|return|if|else|Astro)\b'
      scope: keyword.control.astro
    - match: '\b(true|false|null|undefined)\b'
      scope: constant.language.astro
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.astro
  html_comment:
    - meta_scope: comment.block.html.astro
    - match: '-->'
      pop: true
"#;

const KOTLIN_SYNTAX: &str = r#"%YAML 1.2
---
name: Kotlin
file_extensions: [kt, kts]
scope: source.kotlin
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.kotlin
    - match: '/\*'
      scope: comment.block.kotlin
      push: block_comment
    - match: '"""'
      scope: string.quoted.triple.kotlin
      push: triple_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.kotlin
    - match: "'([^'\\\\]|\\\\.)'"
      scope: string.quoted.single.kotlin
    - match: '@[A-Za-z_][A-Za-z0-9_]*'
      scope: meta.annotation.kotlin
    - match: '\b(package|import|return|if|else|when|for|while|do|break|continue|try|catch|finally|throw|in|is|as|by|where)\b'
      scope: keyword.control.kotlin
    - match: '\b(fun|val|var|class|interface|object|enum|data|sealed|open|abstract|override|private|protected|public|internal|companion|suspend|inline|reified|const|lateinit|init|constructor|typealias|value|annotation)\b'
      scope: storage.type.kotlin
    - match: '\b(Int|Long|Short|Byte|Float|Double|Boolean|Char|String|Unit|Any|Nothing|List|MutableList|Map|MutableMap|Set|Sequence|Flow|Pair|Triple)\b'
      scope: support.type.kotlin
    - match: '\b(true|false|null|this|super|it)\b'
      scope: constant.language.kotlin
    - match: '\b0[xXbB][0-9A-Fa-f_]+[uUlL]*\b|\b\d[\d_]*(\.[\d_]+)?([eE][+-]?\d+)?[fFdDuUlL]*\b'
      scope: constant.numeric.kotlin
    - match: '\b([a-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.kotlin
    - match: '\b([A-Z][A-Za-z0-9_]*)\b'
      scope: entity.name.type.kotlin
  block_comment:
    - meta_scope: comment.block.kotlin
    - match: '\*/'
      pop: true
  triple_string:
    - meta_scope: string.quoted.triple.kotlin
    - match: '"""'
      pop: true
"#;

const ZIG_SYNTAX: &str = r#"%YAML 1.2
---
name: Zig
file_extensions: [zig]
scope: source.zig
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.zig
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.zig
    - match: "'([^'\\\\]|\\\\.)'"
      scope: string.quoted.single.zig
    - match: '@[A-Za-z_][A-Za-z0-9_]*'
      scope: support.function.builtin.zig
    - match: '\b(if|else|switch|while|for|break|continue|return|try|catch|defer|errdefer|orelse|and|or|unreachable|resume|suspend|await|async|nosuspend|asm)\b'
      scope: keyword.control.zig
    - match: '\b(pub|fn|const|var|struct|enum|union|error|opaque|comptime|inline|extern|export|packed|align|volatile|threadlocal|test|usingnamespace|noalias)\b'
      scope: storage.type.zig
    - match: '\b(bool|void|noreturn|anyerror|anytype|anyopaque|type|comptime_int|comptime_float|usize|isize|c_int|c_uint|c_char|f16|f32|f64|f80|f128|[iu]\d+)\b'
      scope: support.type.zig
    - match: '\b(true|false|null|undefined)\b'
      scope: constant.language.zig
    - match: '\b0[xXoObB][0-9A-Fa-f_]+\b|\b\d[\d_]*(\.[\d_]+)?([eEpP][+-]?\d+)?\b'
      scope: constant.numeric.zig
    - match: '\b([A-Za-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.zig
"#;

const HCL_SYNTAX: &str = r#"%YAML 1.2
---
name: Terraform / HCL
file_extensions: [tf, tfvars, hcl]
scope: source.hcl
contexts:
  main:
    - match: '(#|//).*$'
      scope: comment.line.hcl
    - match: '/\*'
      scope: comment.block.hcl
      push: block_comment
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.hcl
    - match: '\b(resource|data|variable|output|locals|module|provider|terraform|backend|dynamic|lifecycle|provisioner|moved|import|check|for_each|count|depends_on|source|version)\b'
      scope: keyword.control.hcl
    - match: '\b(string|number|bool|list|set|map|object|tuple|any)\b'
      scope: support.type.hcl
    - match: '\b(true|false|null)\b'
      scope: constant.language.hcl
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.hcl
    - match: '\b([A-Za-z_][A-Za-z0-9_-]*)\s*(?=\()'
      captures:
        1: entity.name.function.hcl
    - match: '\b(var|local|each|self|path|module)\.[A-Za-z0-9_.-]+'
      scope: variable.other.hcl
  block_comment:
    - meta_scope: comment.block.hcl
    - match: '\*/'
      pop: true
"#;

const POWERSHELL_SYNTAX: &str = r#"%YAML 1.2
---
name: PowerShell
file_extensions: [ps1, psm1, psd1]
scope: source.powershell
contexts:
  main:
    - match: '<#'
      scope: comment.block.powershell
      push: block_comment
    - match: '#.*$'
      scope: comment.line.number-sign.powershell
    - match: '"([^"`]|`.)*"'
      scope: string.quoted.double.powershell
    - match: "'([^']|'')*'"
      scope: string.quoted.single.powershell
    - match: '\$(?:env:|script:|global:|local:|private:)?[A-Za-z_][A-Za-z0-9_]*'
      scope: variable.other.powershell
    - match: '\b(?i)(function|filter|param|begin|process|end|if|elseif|else|switch|for|foreach|while|do|until|break|continue|return|try|catch|finally|throw|trap|class|enum|using|in)\b'
      scope: keyword.control.powershell
    - match: '-(?i)(eq|ne|gt|ge|lt|le|like|notlike|match|notmatch|contains|in|and|or|not|xor|band|bor|is|as|replace|split|join)\b'
      scope: keyword.operator.powershell
    - match: '-[A-Za-z][A-Za-z0-9_-]*'
      scope: entity.other.attribute-name.powershell
    - match: '\b[A-Z][a-z]+-[A-Z][A-Za-z0-9]+\b'
      scope: entity.name.function.powershell
    - match: '\[[A-Za-z0-9_.\[\]]+\]'
      scope: support.type.powershell
    - match: '\b0x[0-9A-Fa-f]+\b|\b\d+(\.\d+)?\b'
      scope: constant.numeric.powershell
  block_comment:
    - meta_scope: comment.block.powershell
    - match: '#>'
      pop: true
"#;

const FISH_SYNTAX: &str = r#"%YAML 1.2
---
name: Fish
file_extensions: [fish]
scope: source.fish
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.fish
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.fish
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.fish
    - match: '\$[A-Za-z_][A-Za-z0-9_]*'
      scope: variable.other.fish
    - match: '\b(function|end|if|else|for|in|while|switch|case|break|continue|return|begin|and|or|not|set|export|source|status|string|math|test|command|builtin|echo|printf)\b'
      scope: keyword.control.fish
    - match: '--?[A-Za-z0-9_-]+'
      scope: entity.other.attribute-name.fish
    - match: '\b\d+\b'
      scope: constant.numeric.fish
"#;

const GRAPHQL_SYNTAX: &str = r#"%YAML 1.2
---
name: GraphQL
file_extensions: [graphql, gql]
scope: source.graphql
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.graphql
    - match: '"""'
      scope: string.quoted.triple.graphql
      push: triple_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.graphql
    - match: '@[A-Za-z_][A-Za-z0-9_]*'
      scope: meta.annotation.graphql
    - match: '\$[A-Za-z_][A-Za-z0-9_]*'
      scope: variable.other.graphql
    - match: '\b(query|mutation|subscription|fragment|on|type|interface|union|enum|input|scalar|extend|directive|schema|implements|repeatable)\b'
      scope: keyword.control.graphql
    - match: '\b(Int|Float|String|Boolean|ID)\b'
      scope: support.type.graphql
    - match: '\b(true|false|null)\b'
      scope: constant.language.graphql
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.graphql
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.graphql
  triple_string:
    - meta_scope: string.quoted.triple.graphql
    - match: '"""'
      pop: true
"#;

const SCSS_SYNTAX: &str = r#"%YAML 1.2
---
name: SCSS
file_extensions: [scss, sass, less]
scope: source.scss
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.scss
    - match: '/\*'
      scope: comment.block.scss
      push: block_comment
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.scss
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.scss
    - match: '@(use|forward|import|mixin|include|function|return|extend|if|else|each|for|while|media|keyframes|supports|layer|container|at-root|debug|warn|error)\b'
      scope: keyword.control.at-rule.scss
    - match: '\$[A-Za-z_-][A-Za-z0-9_-]*'
      scope: variable.other.scss
    - match: '#[0-9A-Fa-f]{3,8}\b'
      scope: constant.other.color.scss
    - match: '\b\d+(\.\d+)?(px|rem|em|vh|vw|vmin|vmax|ch|ex|cm|mm|in|pt|pc|deg|rad|turn|s|ms|fr|%)\b|\b\d+(\.\d+)?\b'
      scope: constant.numeric.scss
    - match: '\b([a-z-]+)\s*(?=:)'
      captures:
        1: support.type.property-name.scss
    - match: '[.#][A-Za-z_-][A-Za-z0-9_-]*'
      scope: entity.other.attribute-name.class.scss
  block_comment:
    - meta_scope: comment.block.scss
    - match: '\*/'
      pop: true
"#;

const WGSL_SYNTAX: &str = r#"%YAML 1.2
---
name: WGSL
file_extensions: [wgsl]
scope: source.wgsl
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.wgsl
    - match: '/\*'
      scope: comment.block.wgsl
      push: block_comment
    - match: '@(vertex|fragment|compute|group|binding|location|builtin|workgroup_size|align|size|interpolate|invariant|must_use|const|id)\b'
      scope: meta.annotation.wgsl
    - match: '\b(fn|struct|var|let|const|override|alias|enable|requires|diagnostic)\b'
      scope: storage.type.wgsl
    - match: '\b(if|else|switch|case|default|for|while|loop|continuing|break|continue|return|discard)\b'
      scope: keyword.control.wgsl
    - match: '\b(bool|f16|f32|i32|u32|vec2|vec3|vec4|mat2x2|mat2x3|mat2x4|mat3x2|mat3x3|mat3x4|mat4x2|mat4x3|mat4x4|array|ptr|atomic|sampler|sampler_comparison|texture_1d|texture_2d|texture_2d_array|texture_3d|texture_cube|texture_multisampled_2d|texture_storage_2d|uniform|storage|workgroup|private|function|read|write|read_write)\b'
      scope: support.type.wgsl
    - match: '\b(true|false)\b'
      scope: constant.language.wgsl
    - match: '\b0x[0-9A-Fa-f]+[iu]?\b|\b\d+(\.\d+)?([eE][+-]?\d+)?[fhiu]?\b'
      scope: constant.numeric.wgsl
    - match: '\b([A-Za-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.wgsl
  block_comment:
    - meta_scope: comment.block.wgsl
    - match: '\*/'
      pop: true
"#;

const PROTOBUF_SYNTAX: &str = r#"%YAML 1.2
---
name: Protobuf
file_extensions: [proto]
scope: source.proto
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.proto
    - match: '/\*'
      scope: comment.block.proto
      push: block_comment
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.proto
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.proto
    - match: '\b(syntax|edition|package|import|public|weak|option|message|enum|service|rpc|returns|stream|oneof|map|repeated|optional|required|reserved|extensions|extend|to|max)\b'
      scope: keyword.control.proto
    - match: '\b(double|float|int32|int64|uint32|uint64|sint32|sint64|fixed32|fixed64|sfixed32|sfixed64|bool|string|bytes)\b'
      scope: support.type.proto
    - match: '\b(true|false)\b'
      scope: constant.language.proto
    - match: '\b0x[0-9A-Fa-f]+\b|\b\d+\b'
      scope: constant.numeric.proto
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.proto
  block_comment:
    - meta_scope: comment.block.proto
    - match: '\*/'
      pop: true
"#;

const NIX_SYNTAX: &str = r#"%YAML 1.2
---
name: Nix
file_extensions: [nix]
scope: source.nix
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.nix
    - match: '/\*'
      scope: comment.block.nix
      push: block_comment
    - match: "''"
      scope: string.quoted.multiline.nix
      push: multiline_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.nix
    - match: '\b(let|in|with|rec|inherit|if|then|else|assert|or|import|builtins|throw|abort)\b'
      scope: keyword.control.nix
    - match: '\b(true|false|null)\b'
      scope: constant.language.nix
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.nix
    - match: '(?:\.\.?|~)?/[A-Za-z0-9_./+-]+'
      scope: string.unquoted.path.nix
  block_comment:
    - meta_scope: comment.block.nix
    - match: '\*/'
      pop: true
  multiline_string:
    - meta_scope: string.quoted.multiline.nix
    - match: "''"
      pop: true
"#;

const PRISMA_SYNTAX: &str = r#"%YAML 1.2
---
name: Prisma
file_extensions: [prisma]
scope: source.prisma
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.prisma
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.prisma
    - match: '@@?[A-Za-z_][A-Za-z0-9_.]*'
      scope: meta.annotation.prisma
    - match: '\b(datasource|generator|model|enum|type|view)\b'
      scope: keyword.control.prisma
    - match: '\b(String|Boolean|Int|BigInt|Float|Decimal|DateTime|Json|Bytes|Unsupported)\b'
      scope: support.type.prisma
    - match: '\b(true|false|null)\b'
      scope: constant.language.prisma
    - match: '\b\d+\b'
      scope: constant.numeric.prisma
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.prisma
"#;

const DART_SYNTAX: &str = r#"%YAML 1.2
---
name: Dart
file_extensions: [dart]
scope: source.dart
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.dart
    - match: '/\*'
      scope: comment.block.dart
      push: block_comment
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.dart
    - match: "'([^'\\\\]|\\\\.)*'"
      scope: string.quoted.single.dart
    - match: '@[A-Za-z_][A-Za-z0-9_]*'
      scope: meta.annotation.dart
    - match: '\b(import|export|part|library|show|hide|as|return|if|else|switch|case|default|for|while|do|break|continue|try|catch|on|finally|throw|rethrow|await|yield|in|is|new)\b'
      scope: keyword.control.dart
    - match: '\b(class|extends|implements|with|mixin|enum|extension|typedef|abstract|sealed|base|interface|final|const|var|late|static|async|sync|get|set|factory|operator|external|required|covariant|void)\b'
      scope: storage.type.dart
    - match: '\b(int|double|num|bool|String|List|Map|Set|Future|Stream|Object|dynamic|Never|Function|Iterable)\b'
      scope: support.type.dart
    - match: '\b(true|false|null|this|super)\b'
      scope: constant.language.dart
    - match: '\b0x[0-9A-Fa-f]+\b|\b\d+(\.\d+)?([eE][+-]?\d+)?\b'
      scope: constant.numeric.dart
    - match: '\b([a-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.dart
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.dart
  block_comment:
    - meta_scope: comment.block.dart
    - match: '\*/'
      pop: true
"#;

const SWIFT_SYNTAX: &str = r#"%YAML 1.2
---
name: Swift
file_extensions: [swift]
scope: source.swift
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.swift
    - match: '/\*'
      scope: comment.block.swift
      push: block_comment
    - match: '"""'
      scope: string.quoted.triple.swift
      push: triple_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.swift
    - match: '@[A-Za-z_][A-Za-z0-9_]*'
      scope: meta.annotation.swift
    - match: '\b(import|return|if|else|guard|switch|case|default|where|for|in|while|repeat|break|continue|fallthrough|do|try|catch|throw|defer|async|await|as|is)\b'
      scope: keyword.control.swift
    - match: '\b(func|let|var|struct|class|enum|protocol|extension|actor|typealias|associatedtype|init|deinit|subscript|static|final|open|public|internal|fileprivate|private|mutating|nonmutating|override|throws|rethrows|inout|some|any|weak|unowned|lazy|indirect|convenience|required)\b'
      scope: storage.type.swift
    - match: '\b(Int|Int8|Int16|Int32|Int64|UInt|Float|Double|Bool|String|Character|Void|Any|AnyObject|Array|Dictionary|Set|Optional|Result|Error|Task)\b'
      scope: support.type.swift
    - match: '\b(true|false|nil|self|Self|super)\b'
      scope: constant.language.swift
    - match: '\b0[xXoObB][0-9A-Fa-f_]+\b|\b\d[\d_]*(\.[\d_]+)?([eE][+-]?\d+)?\b'
      scope: constant.numeric.swift
    - match: '\b([a-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.swift
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.swift
  block_comment:
    - meta_scope: comment.block.swift
    - match: '\*/'
      pop: true
  triple_string:
    - meta_scope: string.quoted.triple.swift
    - match: '"""'
      pop: true
"#;

const ELIXIR_SYNTAX: &str = r#"%YAML 1.2
---
name: Elixir
file_extensions: [ex, exs]
scope: source.elixir
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.elixir
    - match: '"""'
      scope: string.quoted.triple.elixir
      push: triple_string
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.elixir
    - match: '@[a-z_][a-z0-9_]*'
      scope: meta.annotation.elixir
    - match: ':[a-zA-Z_][a-zA-Z0-9_?!]*'
      scope: constant.other.symbol.elixir
    - match: '\b(defmodule|def|defp|defmacro|defmacrop|defstruct|defprotocol|defimpl|defdelegate|defguard|do|end|fn|case|cond|with|if|unless|else|for|in|try|rescue|catch|after|raise|receive|send|alias|import|require|use|quote|unquote|when|and|or|not)\b'
      scope: keyword.control.elixir
    - match: '\b(true|false|nil)\b'
      scope: constant.language.elixir
    - match: '\b0[xXoObB][0-9A-Fa-f_]+\b|\b\d[\d_]*(\.[\d_]+)?\b'
      scope: constant.numeric.elixir
    - match: '\b[A-Z][A-Za-z0-9_]*\b'
      scope: entity.name.type.elixir
  triple_string:
    - meta_scope: string.quoted.triple.elixir
    - match: '"""'
      pop: true
"#;

const INI_DOTENV_SYNTAX: &str = r#"%YAML 1.2
---
name: INI / Config
file_extensions: [ini, cfg, conf, env, editorconfig, properties]
scope: source.ini
contexts:
  main:
    - match: '^\s*[#;].*$'
      scope: comment.line.ini
    - match: '^\s*\[[^\]]+\]'
      scope: entity.name.section.ini
    - match: '^\s*(?:export\s+)?([A-Za-z0-9_.-]+)\s*(?==|:)'
      captures:
        1: variable.other.key.ini
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.ini
    - match: "'[^']*'"
      scope: string.quoted.single.ini
    - match: '\b(true|false|yes|no|on|off)\b'
      scope: constant.language.boolean.ini
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.ini
"#;

const CMAKE_SYNTAX: &str = r#"%YAML 1.2
---
name: CMake
file_extensions: [cmake]
scope: source.cmake
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.cmake
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.cmake
    - match: '\$\{[A-Za-z0-9_.-]+\}'
      scope: variable.other.cmake
    - match: '\b(?i)(if|elseif|else|endif|foreach|endforeach|while|endwhile|function|endfunction|macro|endmacro|return|break|continue|set|unset|option|project|cmake_minimum_required|add_executable|add_library|add_subdirectory|target_link_libraries|target_include_directories|target_compile_options|target_compile_definitions|find_package|include|install|message)\b'
      scope: keyword.control.cmake
    - match: '\b(PUBLIC|PRIVATE|INTERFACE|REQUIRED|OPTIONAL|STATIC|SHARED|OBJECT|ON|OFF|TRUE|FALSE)\b'
      scope: constant.language.cmake
    - match: '\b([A-Za-z_][A-Za-z0-9_]*)\s*(?=\()'
      captures:
        1: entity.name.function.cmake
"#;

const JUSTFILE_SYNTAX: &str = r#"%YAML 1.2
---
name: Justfile
file_extensions: [just]
scope: source.just
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.just
    - match: '"([^"\\]|\\.)*"'
      scope: string.quoted.double.just
    - match: "'[^']*'"
      scope: string.quoted.single.just
    - match: '\{\{[^}]+\}\}'
      scope: variable.other.just
    - match: '^\s*(set|alias|export|import|mod)\b'
      scope: keyword.control.just
    - match: '^(@?[A-Za-z_][A-Za-z0-9_-]*)\s*(?=[^=:]*:(?!=))'
      captures:
        1: entity.name.function.just
    - match: '^([A-Za-z_][A-Za-z0-9_-]*)\s*(?=:=)'
      captures:
        1: variable.other.just
"#;

(comment) @comment
[(string) (character)] @string
(number) @number
(boolean) @boolean
(constant) @constant.builtin
(keyword) @keyword
["fn" "pub" "struct" "enum" "trait" "import" "const" "#test" "test"] @keyword
(operator) @operator
(function_declaration name: (identifier) @function)
(type_declaration name: (identifier) @type)
(constant_declaration (identifier) @constant)
((identifier) @type.builtin
 (#match? @type.builtin "^(i8|i16|i32|i64|u8|u16|u32|u64|usize|f32|f64|str|bool|void)$"))
((identifier) @variable.builtin (#eq? @variable.builtin "self"))
((identifier) @function.call . (arguments))

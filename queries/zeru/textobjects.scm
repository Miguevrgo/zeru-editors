(function_declaration body: (block) @function.inner) @function.outer
(type_declaration body: (declaration_list) @class.inner) @class.outer
(test_case (block) @function.inner) @function.outer
(block) @block.outer
(statement) @statement.outer
(comment) @comment.outer

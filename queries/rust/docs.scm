; File and module docs: inner doc comments (`//!`, `/*! */`).
((line_comment inner: (inner_doc_comment_marker)) @doc
  (#strip! @doc "^\\s*//!\\s?"))

((block_comment inner: (inner_doc_comment_marker)) @doc
  (#strip! @doc "^\\s*/\\*!\\s?|\\s*\\*/\\s*$|^\\s*\\*\\s?"))

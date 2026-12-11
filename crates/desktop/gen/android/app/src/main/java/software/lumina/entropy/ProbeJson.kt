package software.lumina.entropy

/** A value read from a small JSON object. Nested structures and numbers are [ProbeNested]. */
internal sealed interface ProbeValue

internal object ProbeNull : ProbeValue
internal object ProbeNested : ProbeValue
internal data class ProbeText(val text: String) : ProbeValue
internal data class ProbeFlag(val flag: Boolean) : ProbeValue

/**
 * Reads the top-level fields of one small JSON object, such as `/api/health` or
 * `/api/auth/state`. Anything that is not exactly one well-formed object is `null`.
 * Unknown fields are kept; numbers and nested structures are reported as [ProbeNested]
 * so callers never mistake them for strings or flags.
 */
internal object ProbeJson {
  fun parse(body: String): Map<String, ProbeValue>? = Parser(body.trim()).objectBody()

  /** The string field, or `null` when absent or not a string. */
  fun text(fields: Map<String, ProbeValue>, name: String): String? = (fields[name] as? ProbeText)?.text

  /** The boolean field, or `null` when absent or not a boolean. */
  fun flag(fields: Map<String, ProbeValue>, name: String): Boolean? = (fields[name] as? ProbeFlag)?.flag

  /** `true` when the field is present and null, `false` when present and not null, `null` when absent. */
  fun isNull(fields: Map<String, ProbeValue>, name: String): Boolean? = when (fields[name]) {
    null -> null
    ProbeNull -> true
    else -> false
  }

  private class Parser(private val body: String) {
    var index = 0
      private set

    fun objectBody(depth: Int = 0): Map<String, ProbeValue>? {
      skipSpace()
      if (!take('{')) return null
      val fields = mutableMapOf<String, ProbeValue>()
      skipSpace()
      if (take('}')) return fields.takeIf { depth > 0 || peek() == null }
      while (true) {
        skipSpace()
        val key = string() ?: return null
        skipSpace()
        if (!take(':')) return null
        skipSpace()
        fields[key] = value(depth + 1) ?: return null
        skipSpace()
        when (peek()) {
          '}' -> {
            index++
            skipSpace()
            return if (depth > 0 || peek() == null) fields else null
          }
          ',' -> index++
          else -> return null
        }
      }
    }

    private fun value(depth: Int): ProbeValue? {
      if (depth > 32) return null
      if (peek() == '"') return ProbeText(string() ?: return null)
      if (peek() == '{') return objectBody(depth)?.let { ProbeNested }
      if (take('[')) {
        skipSpace()
        if (take(']')) return ProbeNested
        do {
          skipSpace()
          value(depth + 1) ?: return null
          skipSpace()
        } while (take(','))
        if (!take(']')) return null
        return ProbeNested
      }
      return when {
        literal("true") -> ProbeFlag(true)
        literal("false") -> ProbeFlag(false)
        literal("null") -> ProbeNull
        skipNumber() -> ProbeNested
        else -> null
      }
    }

    fun string(): String? {
      if (!take('"')) return null
      val out = StringBuilder()
      while (true) {
        val character = peek() ?: return null
        if (character < ' ') return null
        index++
        if (character == '"') return out.toString()
        if (character != '\\') {
          out.append(character)
          continue
        }
        val escape = peek() ?: return null
        index++
        when (escape) {
          '"', '\\', '/' -> out.append(escape)
          'b' -> out.append('\b')
          'f' -> out.append('\u000C')
          'n' -> out.append('\n')
          'r' -> out.append('\r')
          't' -> out.append('\t')
          'u' -> {
            if (index + 4 > body.length) return null
            val hex = body.substring(index, index + 4)
            if (!hex.matches(HEX_FOUR)) return null
            out.append(hex.toInt(16).toChar())
            index += 4
          }
          else -> return null
        }
      }
    }

    private fun skipNumber(): Boolean {
      val number = NUMBER.matchAt(body, index) ?: return false
      index = number.range.last + 1
      return true
    }

    private fun skipSpace() {
      while (index < body.length && (body[index] == ' ' || body[index] == '\t' || body[index] == '\r' || body[index] == '\n')) index++
    }

    private fun peek(): Char? = if (index < body.length) body[index] else null

    private fun take(expected: Char): Boolean {
      if (peek() != expected) return false
      index++
      return true
    }

    private fun literal(word: String): Boolean {
      if (!body.startsWith(word, index)) return false
      index += word.length
      return true
    }

    private companion object {
      val HEX_FOUR = Regex("[0-9a-fA-F]{4}")
      val NUMBER = Regex("""-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?""")
    }
  }
}

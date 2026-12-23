package com.remotedesktop.core.protocol

/**
 * Minimal, strict JSON model + parser + writer.
 *
 * The core library deliberately avoids `org.json` so that every protocol class
 * is plain Kotlin and runs unchanged in JVM unit tests (Android's `org.json`
 * is a stub on the local unit-test classpath). Behaviour follows RFC 8259:
 * no comments, no trailing commas, no NaN/Infinity, strict number grammar,
 * full `\uXXXX` escape support (surrogate pairs included).
 */
sealed class JsonValue {
    data class Obj(val fields: Map<String, JsonValue>) : JsonValue() {
        operator fun get(key: String): JsonValue? = fields[key]
        fun require(key: String): JsonValue = fields[key] ?: throw JsonException("missing field '$key'")
        fun has(key: String): Boolean = fields.containsKey(key)
        fun string(key: String): String? = (fields[key] as? Str)?.value
        fun stringOrNull(key: String): String? = when (val v = fields[key]) {
            null, is Null -> null
            is Str -> v.value
            else -> throw JsonException("field '$key' must be a string")
        }
        fun long(key: String): Long? = (fields[key] as? Num)?.asLongExact()
        fun int(key: String): Int? = long(key)?.let { if (it < Int.MIN_VALUE || it > Int.MAX_VALUE) throw JsonException("field '$key' out of Int range") else it.toInt() }
        fun double(key: String): Double? = (fields[key] as? Num)?.value
        fun bool(key: String): Boolean? = (fields[key] as? Bool)?.value
        fun obj(key: String): Obj? = fields[key] as? Obj
        fun arr(key: String): Arr? = fields[key] as? Arr
        fun isNull(key: String): Boolean = fields[key] is Null || !fields.containsKey(key)
        fun stringList(key: String): List<String>? = arr(key)?.items?.map { (it as? Str)?.value ?: throw JsonException("field '$key' must be an array of strings") }
    }

    data class Arr(val items: List<JsonValue>) : JsonValue()

    data class Str(val value: String) : JsonValue()

    /** JSON number. Integers that fit in Long keep their exact value in [longValue]. */
    data class Num(val value: Double, val longValue: Long? = null) : JsonValue() {
        fun asLongExact(): Long {
            longValue?.let { return it }
            if (!value.isFinite() || value != Math.floor(value) || Math.abs(value) > 9.007199254740992E15) {
                throw JsonException("number is not an exact integer: $value")
            }
            return value.toLong()
        }
        fun isIntegral(): Boolean = longValue != null || (value.isFinite() && value == Math.floor(value))
    }

    data class Bool(val value: Boolean) : JsonValue()

    object Null : JsonValue()

    companion object {
        val TRUE = Bool(true)
        val FALSE = Bool(false)
        fun of(v: String?): JsonValue = if (v == null) Null else Str(v)
        fun of(v: Boolean): JsonValue = Bool(v)
        fun of(v: Int): JsonValue = Num(v.toDouble(), v.toLong())
        fun of(v: Long): JsonValue = Num(v.toDouble(), v)
        fun of(v: Double): JsonValue {
            if (!v.isFinite()) throw JsonException("non-finite number")
            return Num(v)
        }
    }
}

class JsonException(message: String) : Exception(message)

/** Compact JSON writer. */
object JsonWriter {
    fun write(value: JsonValue): String = StringBuilder().also { writeTo(it, value) }.toString()

    private fun writeTo(sb: StringBuilder, value: JsonValue) {
        when (value) {
            is JsonValue.Null -> sb.append("null")
            is JsonValue.Bool -> sb.append(if (value.value) "true" else "false")
            is JsonValue.Num -> {
                val l = value.longValue
                if (l != null) {
                    sb.append(l)
                } else {
                    val d = value.value
                    if (!d.isFinite()) throw JsonException("non-finite number")
                    if (d == Math.floor(d) && Math.abs(d) < 1e15) sb.append(d.toLong()) else sb.append(d)
                }
            }
            is JsonValue.Str -> writeString(sb, value.value)
            is JsonValue.Arr -> {
                sb.append('[')
                value.items.forEachIndexed { i, v ->
                    if (i > 0) sb.append(',')
                    writeTo(sb, v)
                }
                sb.append(']')
            }
            is JsonValue.Obj -> {
                sb.append('{')
                var first = true
                for ((k, v) in value.fields) {
                    if (!first) sb.append(',')
                    first = false
                    writeString(sb, k)
                    sb.append(':')
                    writeTo(sb, v)
                }
                sb.append('}')
            }
        }
    }

    private fun writeString(sb: StringBuilder, s: String) {
        sb.append('"')
        for (c in s) {
            when (c) {
                '"' -> sb.append("\\\"")
                '\\' -> sb.append("\\\\")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                '\b' -> sb.append("\\b")
                '\u000C' -> sb.append("\\f")
                else -> if (c < ' ' || c in '\u007F'..'\u009F') {
                    sb.append("\\u")
                    sb.append(String.format("%04x", c.code))
                } else {
                    sb.append(c)
                }
            }
        }
        sb.append('"')
    }
}

/** Strict recursive-descent parser. */
object JsonParser {
    private const val MAX_DEPTH = 64

    fun parse(text: String): JsonValue {
        val p = Parser(text)
        p.skipWs()
        val v = p.parseValue(0)
        p.skipWs()
        if (!p.atEnd()) throw JsonException("trailing data at offset ${p.pos}")
        return v
    }

    private class Parser(val s: String) {
        var pos = 0
        fun atEnd() = pos >= s.length
        fun peek(): Char = if (pos < s.length) s[pos] else throw JsonException("unexpected end of input")
        fun next(): Char = if (pos < s.length) s[pos++] else throw JsonException("unexpected end of input")

        fun skipWs() {
            while (pos < s.length) {
                when (s[pos]) {
                    ' ', '\t', '\n', '\r' -> pos++
                    else -> return
                }
            }
        }

        fun parseValue(depth: Int): JsonValue {
            if (depth > MAX_DEPTH) throw JsonException("nesting too deep")
            skipWs()
            return when (val c = peek()) {
                '{' -> parseObj(depth)
                '[' -> parseArr(depth)
                '"' -> JsonValue.Str(parseString())
                't' -> parseLiteral("true", JsonValue.TRUE)
                'f' -> parseLiteral("false", JsonValue.FALSE)
                'n' -> parseLiteral("null", JsonValue.Null)
                else -> if (c == '-' || c in '0'..'9') parseNumber() else throw JsonException("unexpected char '$c' at offset $pos")
            }
        }

        fun parseLiteral(lit: String, value: JsonValue): JsonValue {
            if (s.startsWith(lit, pos)) {
                pos += lit.length
                return value
            }
            throw JsonException("invalid literal at offset $pos")
        }

        fun parseObj(depth: Int): JsonValue.Obj {
            next() // {
            val map = LinkedHashMap<String, JsonValue>()
            skipWs()
            if (peek() == '}') {
                next()
                return JsonValue.Obj(map)
            }
            while (true) {
                skipWs()
                if (peek() != '"') throw JsonException("expected string key at offset $pos")
                val key = parseString()
                skipWs()
                if (next() != ':') throw JsonException("expected ':' at offset $pos")
                val value = parseValue(depth + 1)
                if (map.containsKey(key)) throw JsonException("duplicate key '$key'")
                map[key] = value
                skipWs()
                when (val c = next()) {
                    ',' -> continue
                    '}' -> return JsonValue.Obj(map)
                    else -> throw JsonException("expected ',' or '}' at offset $pos (got '$c')")
                }
            }
        }

        fun parseArr(depth: Int): JsonValue.Arr {
            next() // [
            val items = ArrayList<JsonValue>()
            skipWs()
            if (peek() == ']') {
                next()
                return JsonValue.Arr(items)
            }
            while (true) {
                items.add(parseValue(depth + 1))
                skipWs()
                when (val c = next()) {
                    ',' -> continue
                    ']' -> return JsonValue.Arr(items)
                    else -> throw JsonException("expected ',' or ']' at offset $pos (got '$c')")
                }
            }
        }

        fun parseString(): String {
            next() // opening quote
            val sb = StringBuilder()
            while (true) {
                val c = next()
                when {
                    c == '"' -> return sb.toString()
                    c == '\\' -> {
                        when (val e = next()) {
                            '"' -> sb.append('"')
                            '\\' -> sb.append('\\')
                            '/' -> sb.append('/')
                            'b' -> sb.append('\b')
                            'f' -> sb.append('\u000C')
                            'n' -> sb.append('\n')
                            'r' -> sb.append('\r')
                            't' -> sb.append('\t')
                            'u' -> {
                                if (pos + 4 > s.length) throw JsonException("truncated \\u escape")
                                val hex = s.substring(pos, pos + 4)
                                val code = hex.toIntOrNull(16) ?: throw JsonException("invalid \\u escape '$hex'")
                                pos += 4
                                sb.append(code.toChar())
                            }
                            else -> throw JsonException("invalid escape '\\$e'")
                        }
                    }
                    c < ' ' -> throw JsonException("unescaped control character in string at offset $pos")
                    else -> sb.append(c)
                }
            }
        }

        fun parseNumber(): JsonValue.Num {
            val start = pos
            if (peek() == '-') pos++
            when {
                peek() == '0' -> pos++
                peek() in '1'..'9' -> while (!atEnd() && s[pos] in '0'..'9') pos++
                else -> throw JsonException("invalid number at offset $start")
            }
            var isInt = true
            if (!atEnd() && s[pos] == '.') {
                isInt = false
                pos++
                if (atEnd() || s[pos] !in '0'..'9') throw JsonException("invalid fraction at offset $pos")
                while (!atEnd() && s[pos] in '0'..'9') pos++
            }
            if (!atEnd() && (s[pos] == 'e' || s[pos] == 'E')) {
                isInt = false
                pos++
                if (!atEnd() && (s[pos] == '+' || s[pos] == '-')) pos++
                if (atEnd() || s[pos] !in '0'..'9') throw JsonException("invalid exponent at offset $pos")
                while (!atEnd() && s[pos] in '0'..'9') pos++
            }
            val raw = s.substring(start, pos)
            val d = raw.toDoubleOrNull() ?: throw JsonException("invalid number '$raw'")
            if (!d.isFinite()) throw JsonException("number out of range '$raw'")
            val l = if (isInt) raw.toLongOrNull() else null
            return JsonValue.Num(d, l)
        }
    }
}

/** Ergonomic builders. */
object Json {
    fun obj(vararg pairs: Pair<String, JsonValue?>): JsonValue.Obj {
        val map = LinkedHashMap<String, JsonValue>()
        for ((k, v) in pairs) map[k] = v ?: JsonValue.Null
        return JsonValue.Obj(map)
    }

    fun obj(map: Map<String, JsonValue>): JsonValue.Obj = JsonValue.Obj(LinkedHashMap(map))
    fun arr(items: List<JsonValue>): JsonValue.Arr = JsonValue.Arr(items)
    fun str(v: String): JsonValue = JsonValue.Str(v)
    fun num(v: Int): JsonValue = JsonValue.of(v)
    fun num(v: Long): JsonValue = JsonValue.of(v)
    fun num(v: Double): JsonValue = JsonValue.of(v)
    fun bool(v: Boolean): JsonValue = JsonValue.of(v)
    val NULL: JsonValue = JsonValue.Null
    fun stringify(v: JsonValue): String = JsonWriter.write(v)
    fun parse(text: String): JsonValue = JsonParser.parse(text)
}

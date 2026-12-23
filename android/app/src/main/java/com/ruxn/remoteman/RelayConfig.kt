package com.ruxn.remoteman

/** Self-hosted `remoteman-relay` configuration used by Android and Android TV viewers. */
data class RelayConfig(
    val addr: String = "",
    val tlsAddr: String? = null,
    val tlsCertFp: String? = null,
    val token: String? = null,
) {
    val isConfigured: Boolean
        get() = addr.isNotBlank() || !tlsAddr.isNullOrBlank()

    fun normalized(): RelayConfig = RelayConfig(
        addr = addr.trim(),
        tlsAddr = tlsAddr?.trim()?.ifEmpty { null },
        tlsCertFp = tlsCertFp?.trim()?.lowercase()?.ifEmpty { null },
        token = token?.trim()?.ifEmpty { null },
    )

    companion object {
        /** Pick per-computer override when configured, otherwise global; inherit global token if omitted. */
        fun effective(overrideCfg: RelayConfig?, global: RelayConfig): RelayConfig? {
            val g = global.normalized()
            val ov = overrideCfg?.normalized()
            if (ov != null && ov.isConfigured) {
                return if (ov.token == null) ov.copy(token = g.token) else ov
            }
            return g.takeIf { it.isConfigured }
        }
    }
}

/** Active transport path matching `rm_client_connection_path` / `ConnectionPath`. */
enum class ConnectionPath(val code: Int, val label: String) {
    Unknown(0, ""),
    Direct(1, "Direct"),
    RelayedUdp(2, "Relayed (UDP)"),
    RelayedTls(3, "Relayed (TLS)");

    val isRelayed: Boolean get() = this == RelayedUdp || this == RelayedTls

    companion object {
        fun fromCode(code: Int): ConnectionPath = entries.firstOrNull { it.code == code } ?: Unknown
    }
}

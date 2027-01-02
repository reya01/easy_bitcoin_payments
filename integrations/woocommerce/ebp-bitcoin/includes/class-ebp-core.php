<?php
/**
 * Pure logic with no WordPress dependencies, so it can be unit tested with
 * plain PHP (see integrations/woocommerce/tests/core-test.php).
 *
 * @package EBP_Bitcoin
 */

if ( ! defined( 'ABSPATH' ) && ! defined( 'EBP_TESTING' ) ) {
	exit;
}

class EBP_Core {

	const SIGNATURE_TOLERANCE_SECS = 300;

	/**
	 * Verify an X-EBP-Signature header: "t=<unix>,v1=<hex HMAC_SHA256(secret, "<t>.<body>")>".
	 * Rejects malformed headers, wrong signatures and stale timestamps.
	 */
	public static function verify_signature( $secret, $header, $body, $now, $tolerance = self::SIGNATURE_TOLERANCE_SECS ) {
		if ( ! is_string( $secret ) || '' === $secret || ! is_string( $header ) ) {
			return false;
		}
		$timestamp = null;
		$signature = null;
		foreach ( explode( ',', $header ) as $part ) {
			$part = trim( $part );
			if ( 0 === strpos( $part, 't=' ) ) {
				$value = substr( $part, 2 );
				if ( '' !== $value && ctype_digit( $value ) ) {
					$timestamp = (int) $value;
				}
			} elseif ( 0 === strpos( $part, 'v1=' ) ) {
				$signature = substr( $part, 3 );
			}
		}
		if ( null === $timestamp || null === $signature || '' === $signature ) {
			return false;
		}
		if ( abs( $now - $timestamp ) > $tolerance ) {
			return false;
		}
		$expected = hash_hmac( 'sha256', $timestamp . '.' . $body, $secret );
		return hash_equals( $expected, $signature );
	}

	/**
	 * What the shop should do for an invoice status reported by the EBP server.
	 * The status always comes from asking the server, never from the webhook alone.
	 *
	 * @return string One of: paid, underpaid, expired, ignore.
	 */
	public static function action_for_status( $status ) {
		switch ( $status ) {
			case 'paid':
			case 'overpaid':
				return 'paid';
			case 'underpaid':
				return 'underpaid';
			case 'expired':
			case 'cancelled':
				return 'expired';
			default:
				return 'ignore';
		}
	}

	/** The order reference we give the server, and how we read it back. */
	public static function order_ref( $order_id ) {
		return 'wc-' . (int) $order_id;
	}

	public static function order_id_from_ref( $ref ) {
		if ( is_string( $ref ) && preg_match( '/^wc-(\d+)$/', $ref, $m ) ) {
			return (int) $m[1];
		}
		return 0;
	}

	/** Minor-unit decimals for a currency code (multi-currency safe). */
	public static function currency_decimals( $currency, $fallback = 2 ) {
		$code = strtoupper( trim( (string) $currency ) );
		if ( in_array( $code, array( 'BIF', 'CLP', 'DJF', 'GNF', 'ISK', 'JPY', 'KMF', 'KRW', 'MGA', 'PYG', 'RWF', 'UGX', 'VND', 'VUV', 'XAF', 'XOF', 'XPF' ), true ) ) {
			return 0;
		}
		if ( in_array( $code, array( 'BHD', 'IQD', 'JOD', 'KWD', 'LYD', 'OMR', 'TND' ), true ) ) {
			return 3;
		}
		return max( 0, (int) $fallback );
	}

	/** Money as a plain decimal string with the shop currency's number of decimals. */
	public static function format_amount( $total, $decimals ) {
		return number_format( (float) $total, max( 0, (int) $decimals ), '.', '' );
	}

	/** Trim, drop trailing slashes, accept only http(s) URLs. Empty string when invalid. */
	public static function normalize_server_url( $url ) {
		$url = rtrim( trim( (string) $url ), '/' );
		if ( ! preg_match( '#^https?://[^\s/]+#i', $url ) ) {
			return '';
		}
		return $url;
	}

	/** Plain http is only acceptable for a server on the same machine. */
	public static function is_secure_enough( $url ) {
		if ( 0 === stripos( $url, 'https://' ) ) {
			return true;
		}
		$host = strtolower( (string) parse_url( $url, PHP_URL_HOST ) );
		return in_array( $host, array( 'localhost', '127.0.0.1', '::1', '[::1]' ), true );
	}

	/**
	 * Verify a server-returned checkout_url is a clean http(s) invoice link
	 * (`/i/<invoice_id>`), with no embedded credentials, no query/fragment
	 * injection, and no https->http downgrade. Allows legitimate split-horizon
	 * setups (e.g. Docker internal server_url with public or loopback
	 * checkout_url, or Own Domain migrations from an alias) while blocking
	 * javascript:/data: schemes, path mismatches, and off-host plain HTTP.
	 */
	public static function is_safe_checkout_url( $checkout_url, $server_url, $invoice_id = '' ) {
		$checkout = trim( (string) $checkout_url );
		$server   = self::normalize_server_url( $server_url );
		if ( '' === $checkout || '' === $server ) {
			return false;
		}
		if ( preg_match( '/[\x00-\x20\x7f]/', $checkout ) ) {
			return false;
		}
		$cp = parse_url( $checkout );
		$sp = parse_url( $server );
		if ( ! is_array( $cp ) || ! is_array( $sp ) ) {
			return false;
		}
		$cs = strtolower( (string) ( isset( $cp['scheme'] ) ? $cp['scheme'] : '' ) );
		$ss = strtolower( (string) ( isset( $sp['scheme'] ) ? $sp['scheme'] : '' ) );
		if ( ! in_array( $cs, array( 'http', 'https' ), true ) ) {
			return false;
		}
		if ( 'https' === $ss && 'http' === $cs ) {
			return false;
		}
		$ch = strtolower( (string) ( isset( $cp['host'] ) ? $cp['host'] : '' ) );
		$sh = strtolower( (string) ( isset( $sp['host'] ) ? $sp['host'] : '' ) );
		if ( '' === $ch || ! empty( $cp['user'] ) || ! empty( $cp['pass'] ) ) {
			return false;
		}
		if ( ! empty( $cp['query'] ) || ! empty( $cp['fragment'] ) ) {
			return false;
		}
		$path = isset( $cp['path'] ) ? (string) $cp['path'] : '';
		$id   = trim( (string) $invoice_id );
		if ( '' !== $id ) {
			if ( $path !== '/i/' . $id ) {
				return false;
			}
		} elseif ( ! preg_match( '#^/i/[A-Za-z0-9_-]+$#', $path ) ) {
			return false;
		}
		// Plain http checkout URLs are only accepted on the same host as server_url
		// or on loopback (e.g. Docker container talking to host.docker.internal
		// while browser reaches 127.0.0.1 / localhost).
		if ( 'http' === $cs && $ch !== $sh && ! in_array( $ch, array( 'localhost', '127.0.0.1', '::1', '[::1]' ), true ) ) {
			return false;
		}
		return true;
	}

	/**
	 * Could the payment server call this shop address? It refuses to call
	 * addresses that only work on one computer or network. Returns '' when the
	 * address looks public, 'refused' when the server will refuse it (localhost,
	 * *.internal, private or loopback IP numbers), or 'probably_local' for
	 * names that usually exist only on one computer (*.local, *.test, a name
	 * without a dot).
	 */
	public static function reachability_problem( $url ) {
		$host = strtolower( trim( (string) parse_url( (string) $url, PHP_URL_HOST ), '[]' ) );
		$host = rtrim( $host, '.' );
		if ( '' === $host ) {
			return '';
		}
		if ( 'localhost' === $host || '.localhost' === substr( $host, -10 ) || '.internal' === substr( $host, -9 ) ) {
			return 'refused';
		}
		if ( false !== filter_var( $host, FILTER_VALIDATE_IP ) ) {
			return false === filter_var( $host, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE ) ? 'refused' : '';
		}
		if ( false === strpos( $host, '.' ) || '.local' === substr( $host, -6 ) || '.test' === substr( $host, -5 ) ) {
			return 'probably_local';
		}
		return '';
	}

	/**
	 * Does the invoice still match the order? The order total can change after
	 * the invoice was made (an admin edits the order, a coupon is added); a payment
	 * for the old amount must not silently complete the changed order.
	 */
	public static function amounts_match( $inv_currency, $inv_amount, $currency, $total, $decimals ) {
		if ( ! is_string( $inv_currency ) || '' === $inv_currency || ! is_numeric( $inv_amount ) ) {
			return false;
		}
		if ( strtoupper( $inv_currency ) !== strtoupper( (string) $currency ) ) {
			return false;
		}
		$half_unit = 0.5 / pow( 10, max( 0, (int) $decimals ) );
		return abs( (float) $inv_amount - (float) $total ) < $half_unit;
	}

	/** Body for POST /api/v1/invoices. */
	public static function invoice_request( $order_id, $currency, $total, $decimals, $expiry_minutes = null, $return_url = '' ) {
		$body = array(
			'order_id' => self::order_ref( $order_id ),
			'fiat'     => array(
				'currency' => strtoupper( (string) $currency ),
				'amount'   => self::format_amount( $total, $decimals ),
			),
			'metadata' => array( 'source' => 'woocommerce' ),
		);
		if ( is_string( $return_url ) && preg_match( '#^https?://[^\s]+$#i', $return_url ) ) {
			$body['return_url'] = $return_url;
		}
		if ( $expiry_minutes ) {
			$body['expiry_minutes'] = (int) $expiry_minutes;
		}
		return $body;
	}

	const WATCH_MIN_ORDERS    = 5; // Bitcoin orders in a week, none paid, before we warn.
	const WATCH_MIN_FAILURES  = 3; // Hourly server checks in a row that must fail.

	/**
	 * Shop-side tripwire: things the shop can notice WITHOUT trusting the
	 * payment server. Returns a list of array( code, title, detail ).
	 *
	 * @param array $stats created_7d, paid_7d, server_failures.
	 */
	public static function evaluate_watch( array $stats ) {
		$issues  = array();
		$created = isset( $stats['created_7d'] ) ? (int) $stats['created_7d'] : 0;
		$paid    = isset( $stats['paid_7d'] ) ? (int) $stats['paid_7d'] : 0;
		$fails   = isset( $stats['server_failures'] ) ? (int) $stats['server_failures'] : 0;

		if ( $created >= self::WATCH_MIN_ORDERS && 0 === $paid ) {
			$issues[] = array(
				'no_payments',
				'Bitcoin orders are not getting paid',
				sprintf( '%d customers chose Bitcoin in the last 7 days and none of those orders was marked paid. Check your own wallet. If it received money, the connection is broken; if not, something may be wrong with your payment server. You can turn Bitcoin off in WooCommerce > Settings > Payments while you look.', $created ),
			);
		}
		if ( $fails >= self::WATCH_MIN_FAILURES ) {
			$issues[] = array(
				'server_down',
				'Your payment server is not answering',
				sprintf( 'Your shop could not reach your payment server on the last %d hourly checks. Customers who choose Bitcoin will not be able to pay until it is back.', $fails ),
			);
		}
		return $issues;
	}

	const MAX_WEBHOOK_BODY_BYTES = 65536; // 64 KiB cap before HMAC verification.

	/**
	 * Read a webhook request body up to $max_bytes. Returns false when the
	 * Content-Length header or actual stream exceeds the limit so oversized
	 * unauthenticated POSTs cannot waste PHP memory/CPU before HMAC verification.
	 *
	 * @param string          $stream_path    Stream path (typically 'php://input').
	 * @param int|string|null $content_length Optional Content-Length header value.
	 * @param int             $max_bytes      Maximum permitted payload size in bytes.
	 * @return string|false
	 */
	public static function read_bounded_body( $stream_path, $content_length = null, $max_bytes = self::MAX_WEBHOOK_BODY_BYTES ) {
		if ( null !== $content_length && '' !== (string) $content_length ) {
			if ( is_numeric( $content_length ) && (int) $content_length > $max_bytes ) {
				return false;
			}
		}
		$raw = file_get_contents( $stream_path, false, null, 0, $max_bytes + 1 );
		if ( false === $raw ) {
			return '';
		}
		if ( strlen( $raw ) > $max_bytes ) {
			return false;
		}
		return $raw;
	}
}

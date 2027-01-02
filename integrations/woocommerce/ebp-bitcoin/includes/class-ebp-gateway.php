<?php
/**
 * The "Bitcoin" payment method.
 *
 * @package EBP_Bitcoin
 */

if ( ! defined( 'ABSPATH' ) ) {
	exit;
}

class EBP_Gateway extends WC_Payment_Gateway {

	public function __construct() {
		$this->id                 = 'ebp_bitcoin';
		$this->method_title       = __( 'Bitcoin (Easy Bitcoin Payments)', 'ebp-bitcoin' );
		$this->method_description = __( 'Accept Bitcoin through your own Easy Bitcoin Payments server. Customers pay on a hosted checkout page; the order is marked paid automatically.', 'ebp-bitcoin' );
		$this->has_fields         = false;
		$this->supports           = array( 'products' );

		$this->init_form_fields();
		$this->init_settings();

		$this->title       = $this->get_option( 'title', __( 'Bitcoin', 'ebp-bitcoin' ) );
		$this->description = $this->get_option( 'description', __( 'Pay with Bitcoin from any Bitcoin wallet app. You will finish on a secure payment page.', 'ebp-bitcoin' ) );

		add_action( 'woocommerce_update_options_payment_gateways_' . $this->id, array( $this, 'process_admin_options' ) );
		add_action( 'woocommerce_api_' . $this->id, array( $this, 'handle_webhook' ) );
	}

	public function webhook_url() {
		return add_query_arg( 'wc-api', $this->id, home_url( '/' ) );
	}

	public function init_form_fields() {
		$this->form_fields = array(
			'connect_steps'  => array(
				'title'       => __( 'Connect your shop in 3 steps', 'ebp-bitcoin' ),
				'type'        => 'title',
				'description' => '<ol style="list-style:decimal;margin-left:1.5em">'
					. '<li>' . esc_html__( 'ON YOUR PAYMENT SERVER (a different website from this one): open its admin page, your server address followed by /admin, and tap Connect in the bar at the bottom of the screen. Copy the address from card 1 into the Server address box below. For the API key, use the one you saved during setup; only if you lost it, make a new one in card 2.', 'ebp-bitcoin' ) . '</li>'
					. '<li>' . esc_html__( 'ON YOUR WOOCOMMERCE SITE (this page): copy "Your shop\'s notification address" shown further down this page. ON YOUR PAYMENT SERVER: paste it into card 3 ("Your shop\'s webhook address") and press Save address. A box labelled "Signing secret" appears once: press Copy, and save it in your password manager too. ON YOUR WOOCOMMERCE SITE: paste it into the Signing secret box below. No box? On your payment server press "New signing secret" instead.', 'ebp-bitcoin' ) . '</li>'
					. '<li>' . esc_html__( 'ON YOUR WOOCOMMERCE SITE: tick Enable and press Save changes. A green message means it works; a red one says what to fix. Then ON YOUR PAYMENT SERVER press Send a test notification on the Connect tab.', 'ebp-bitcoin' ) . '</li>'
					. '</ol>'
					. '<p><strong>' . esc_html__( 'Experimental software. A payment server in test mode takes play-money (signet) coins only; one set to real money takes real bitcoin: keep amounts small.', 'ebp-bitcoin' ) . '</strong></p>',
			),
			'enabled'        => array(
				'title'   => __( 'Enable', 'ebp-bitcoin' ),
				'type'    => 'checkbox',
				'label'   => __( 'Accept Bitcoin', 'ebp-bitcoin' ),
				'default' => 'no',
			),
			'server_url'     => array(
				'title'       => __( 'Server address', 'ebp-bitcoin' ),
				'type'        => 'text',
				'description' => __( 'Your payment server, from card 1 on the Connect tab of its admin page (a different website from this one). Example: https://pay.myshop.com', 'ebp-bitcoin' ),
				'desc_tip'    => false,
				'default'     => '',
				'placeholder' => 'https://',
			),
			'api_key'        => array(
				'title'       => __( 'API key', 'ebp-bitcoin' ),
				'type'        => 'password',
				'description' => __( 'The key you saved during setup. Lost it? On your payment server, make a new one: Connect tab, card 2.', 'ebp-bitcoin' ),
				'default'     => '',
			),
			'webhook_secret' => array(
				'title'       => __( 'Signing secret', 'ebp-bitcoin' ),
				'type'        => 'password',
				'description' => __( 'From your payment server: Connect tab, card 3 (shown once when you save the address).', 'ebp-bitcoin' ),
				'default'     => '',
			),
			'webhook_info'   => array(
				'title'       => __( 'Your shop\'s notification address', 'ebp-bitcoin' ),
				'type'        => 'title',
				'description' => __( 'Paste this into your payment server (Connect tab, card 3):', 'ebp-bitcoin' ) . '<br><code>' . esc_html( $this->webhook_url() ) . '</code>',
			),
			'title'          => array(
				'title'   => __( 'Name shown to customers', 'ebp-bitcoin' ),
				'type'    => 'text',
				'default' => __( 'Bitcoin', 'ebp-bitcoin' ),
			),
			'description'    => array(
				'title'   => __( 'Message shown to customers', 'ebp-bitcoin' ),
				'type'    => 'textarea',
				'default' => __( 'Pay with Bitcoin from any Bitcoin wallet app. You will finish on a secure payment page.', 'ebp-bitcoin' ),
			),
		);
	}

	private function client() {
		return new EBP_Client( $this->get_option( 'server_url' ), $this->get_option( 'api_key' ) );
	}

	public function is_available() {
		if ( 'yes' !== $this->enabled ) {
			return false;
		}
		return '' !== EBP_Core::normalize_server_url( $this->get_option( 'server_url' ) )
			&& '' !== $this->get_option( 'api_key' );
	}

	/** After saving, tell the merchant plainly whether the connection works. */
	public function process_admin_options() {
		$saved = parent::process_admin_options();

		$url = EBP_Core::normalize_server_url( $this->get_option( 'server_url' ) );
		if ( '' === $url ) {
			WC_Admin_Settings::add_error( __( 'Bitcoin: the server address is missing or does not start with https://', 'ebp-bitcoin' ) );
			return $saved;
		}
		if ( ! EBP_Core::is_secure_enough( $url ) ) {
			WC_Admin_Settings::add_message( __( 'Bitcoin (warning): your server address uses http:// instead of https://. The gateway stays active, but your API key will be sent unencrypted over the network; switch to https:// as soon as possible.', 'ebp-bitcoin' ) );
		}
		$reach = EBP_Core::reachability_problem( $this->webhook_url() );
		if ( 'refused' === $reach ) {
			WC_Admin_Settings::add_error( __( 'Bitcoin: your shop\'s own address only works on this computer or network, so the payment server will refuse to send payment notices to it. Orders would never be marked paid. Use a shop with a public https:// address.', 'ebp-bitcoin' ) );
		} elseif ( 'probably_local' === $reach ) {
			WC_Admin_Settings::add_error( __( 'Bitcoin: your shop\'s address looks like one that only works on your own computer. If the payment server is on the internet it will not be able to send payment notices to it.', 'ebp-bitcoin' ) );
		}
		$client = new EBP_Client( $url, $this->get_option( 'api_key' ) );
		$health = $client->health();
		if ( is_wp_error( $health ) ) {
			WC_Admin_Settings::add_error( sprintf(
					/* translators: %s: the error message */
					__( 'Bitcoin: could not reach your payment server (%s).', 'ebp-bitcoin' ),
					$health->get_error_message()
				) );
			return $saved;
		}
		// Clear any stale "server not answering" admin notice once a live health check succeeds.
		if ( class_exists( 'EBP_Watch' ) ) {
			update_option( EBP_Watch::FAILURES, 0, false );
			$issues = get_option( EBP_Watch::ISSUES, array() );
			if ( is_array( $issues ) && isset( $issues['server_down'] ) ) {
				unset( $issues['server_down'] );
				if ( empty( $issues ) ) {
					delete_option( EBP_Watch::ISSUES );
				} else {
					update_option( EBP_Watch::ISSUES, $issues, false );
				}
			}
		}
		$key = $client->check_key();
		if ( is_wp_error( $key ) ) {
			WC_Admin_Settings::add_error( __( 'Bitcoin: the server answered, but the API key was not accepted. Make a new one in the dashboard and paste it here.', 'ebp-bitcoin' ) );
			return $saved;
		}
		if ( '' === $this->get_option( 'webhook_secret' ) ) {
			WC_Admin_Settings::add_error( __( 'Bitcoin: connected, but the signing secret is empty, so paid orders cannot be marked paid automatically.', 'ebp-bitcoin' ) );
			return $saved;
		}
		WC_Admin_Settings::add_message( __( 'Bitcoin: connected to your payment server.', 'ebp-bitcoin' ) );
		return $saved;
	}

	/** Decimal places matching the order's currency (safe on multi-currency shops). */
	private function order_decimals( $order ) {
		$order_currency = strtoupper( (string) $order->get_currency() );
		if ( function_exists( 'get_woocommerce_currency' ) && strtoupper( (string) get_woocommerce_currency() ) === $order_currency ) {
			return wc_get_price_decimals();
		}
		return EBP_Core::currency_decimals( $order_currency, wc_get_price_decimals() );
	}

	/**
	 * Run a short critical section under a per-order lock so concurrent webhooks
	 * and the hourly safety check never apply duplicate transitions on stale order data.
	 */
	private function with_order_lock( $order_id, callable $fn ) {
		if ( ! function_exists( 'add_option' ) || ! function_exists( 'delete_option' ) ) {
			return $fn();
		}
		$lock_key = 'ebp_bitcoin_lock_' . (int) $order_id;
		$now      = time();
		$acquired = false;
		for ( $attempt = 0; $attempt < 6; $attempt++ ) {
			if ( add_option( $lock_key, $now, '', 'no' ) ) {
				$acquired = true;
				break;
			}
			$started = (int) get_option( $lock_key, 0 );
			if ( $started > 0 && ( $now - $started ) > 15 ) {
				delete_option( $lock_key );
				continue;
			}
			usleep( 100000 );
			$now = time();
		}
		try {
			return $fn();
		} finally {
			if ( $acquired ) {
				delete_option( $lock_key );
			}
		}
	}

	/**
	 * Resolve the client IP for checkout throttling.
	 *
	 * Defaults strictly to REMOTE_ADDR so an attacker cannot bypass or spoof
	 * limits via X-Real-IP / X-Forwarded-For. Sites behind a trusted reverse
	 * proxy can opt in with `add_filter( 'ebp_checkout_trust_proxy_headers', '__return_true' )`,
	 * which inspects X-Forwarded-For from right to left (taking the rightmost
	 * public IP appended by the trusted proxy chain).
	 */
	private function checkout_client_ip() {
		$remote = ! empty( $_SERVER['REMOTE_ADDR'] )
			? trim( (string) sanitize_text_field( wp_unslash( $_SERVER['REMOTE_ADDR'] ) ) )
			: '';
		$trust_proxy = (bool) apply_filters( 'ebp_checkout_trust_proxy_headers', false );
		if ( $trust_proxy && ! empty( $_SERVER['HTTP_X_FORWARDED_FOR'] ) ) {
			$raw_xff = (string) sanitize_text_field( wp_unslash( $_SERVER['HTTP_X_FORWARDED_FOR'] ) );
			$parts   = array_reverse( explode( ',', $raw_xff ) );
			foreach ( $parts as $candidate ) {
				$candidate = trim( $candidate );
				if ( '' !== $candidate && false !== filter_var( $candidate, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE ) ) {
					return $candidate;
				}
			}
		}
		return $remote;
	}

	/**
	 * Canonicalize a public IP for rate-limit bucketing (collapsing IPv6 to /56
	 * so rotating addresses within one /64 allocation shares a single bucket).
	 * Returns empty string for invalid, loopback, private, or reserved IPs.
	 */
	private function canonical_public_ip_bucket( $ip ) {
		$ip = trim( (string) $ip );
		if ( '' === $ip || false === filter_var( $ip, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE ) ) {
			return '';
		}
		$packed = @inet_pton( $ip );
		if ( false === $packed ) {
			return '';
		}
		if ( 16 === strlen( $packed ) ) {
			// Unwrap IPv4-mapped IPv6 (::ffff:a.b.c.d) to its IPv4 address.
			if ( 0 === substr_compare( $packed, "\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xff", 0, 12 ) ) {
				$v4 = @inet_ntop( substr( $packed, 12, 4 ) );
				if ( false === $v4 || false === filter_var( $v4, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE ) ) {
					return '';
				}
				return $v4;
			}
			// Mask IPv6 to /56 (keep first 7 bytes, zero remaining 9 bytes).
			$masked = substr( $packed, 0, 7 ) . str_repeat( "\x00", 9 );
			$ntop   = @inet_ntop( $masked );
			return false === $ntop ? '' : ( $ntop . '/56' );
		}
		$ntop = @inet_ntop( $packed );
		return false === $ntop ? '' : $ntop;
	}

	/**
	 * Lightweight per-public-IP rate limit for new unpaid Bitcoin checkouts (10 per 10 min)
	 * so an unauthenticated guest-checkout bot cannot flood the payment server or
	 * burn Branta verification codes. Existing order retries, shop admins, and
	 * loopback/private IPs (so local tests and unconfigured proxy setups never
	 * lock out real shoppers) are exempt.
	 */
	private function check_checkout_rate_limit() {
		if ( function_exists( 'current_user_can' ) && current_user_can( 'manage_woocommerce' ) ) {
			return true;
		}
		$bucket_ip = $this->canonical_public_ip_bucket( $this->checkout_client_ip() );
		if ( '' === $bucket_ip ) {
			return true;
		}
		$window = 10 * MINUTE_IN_SECONDS;
		$limit  = (int) apply_filters( 'ebp_checkout_ip_limit_per_10min', 10 );
		if ( $limit <= 0 ) {
			return true;
		}
		$key = 'ebp_chk_' . substr( hash( 'sha256', $bucket_ip ), 0, 24 );

		// When a persistent external object cache (Redis/Memcached) is active, use
		// atomic cache increments to avoid RMW races and never touch wp_options.
		if ( function_exists( 'wp_using_ext_object_cache' ) && wp_using_ext_object_cache() && function_exists( 'wp_cache_add' ) && function_exists( 'wp_cache_incr' ) ) {
			$group = 'ebp_ratelimit';
			if ( wp_cache_add( $key, 1, $group, $window ) ) {
				return true;
			}
			$count = wp_cache_incr( $key, 1, $group );
			if ( false === $count ) {
				wp_cache_set( $key, 1, $group, $window );
				return true;
			}
			return (int) $count <= $limit;
		}

		if ( ! function_exists( 'get_transient' ) || ! function_exists( 'set_transient' ) ) {
			return true;
		}
		$now = time();

		// Guard wp_options against transient-row bloat during a distributed IP flood:
		// cap distinct new transient keys created per 10-minute window.
		$global_limit = (int) apply_filters( 'ebp_checkout_global_limit_per_10min', 120 );
		if ( $global_limit > 0 ) {
			$g_key   = 'ebp_chk_global';
			$g_state = get_transient( $g_key );
			if ( ! is_array( $g_state ) || empty( $g_state['start'] ) || ( $now - (int) $g_state['start'] ) >= $window ) {
				set_transient( $g_key, array( 'start' => $now, 'count' => 1 ), $window );
			} else {
				$g_count = (int) ( $g_state['count'] ?? 0 );
				if ( $g_count >= $global_limit ) {
					return false;
				}
				$g_state['count'] = $g_count + 1;
				$g_remaining      = max( 1, $window - ( $now - (int) $g_state['start'] ) );
				set_transient( $g_key, $g_state, $g_remaining );
			}
		}

		$state = get_transient( $key );
		if ( ! is_array( $state ) || empty( $state['start'] ) || ( $now - (int) $state['start'] ) >= $window ) {
			set_transient(
				$key,
				array(
					'start' => $now,
					'count' => 1,
				),
				$window
			);
			return true;
		}
		$count = (int) ( $state['count'] ?? 0 );
		if ( $count >= $limit ) {
			return false;
		}
		$state['count'] = $count + 1;
		$remaining      = max( 1, $window - ( $now - (int) $state['start'] ) );
		set_transient( $key, $state, $remaining );
		return true;
	}

	public function process_payment( $order_id ) {
		$order = wc_get_order( $order_id );
		if ( ! $order ) {
			return array( 'result' => 'failure' );
		}
		if ( $order->is_paid() ) {
			return array(
				'result'   => 'success',
				'redirect' => $this->get_return_url( $order ),
			);
		}

		$existing = $order->get_meta( '_ebp_checkout_url' );
		if ( ! $existing && ! $this->check_checkout_rate_limit() ) {
			wc_add_notice( __( 'Too many Bitcoin checkout attempts in a short time. Please wait a few minutes and try again.', 'ebp-bitcoin' ), 'error' );
			return array( 'result' => 'failure' );
		}
		$body     = EBP_Core::invoice_request(
			$order->get_id(),
			$order->get_currency(),
			$order->get_total(),
			$this->order_decimals( $order ),
			null,
			$this->get_return_url( $order )
		);
		// The server returns the same open invoice for a repeated order reference.
		$invoice = $this->client()->create_invoice( $body );
		if (
			is_wp_error( $invoice )
			|| empty( $invoice['checkout_url'] )
			|| empty( $invoice['id'] )
			|| ! EBP_Core::is_safe_checkout_url( $invoice['checkout_url'], $this->get_option( 'server_url' ), $invoice['id'] )
		) {
			$detail = is_wp_error( $invoice ) ? $invoice->get_error_message() : 'unexpected answer or unsafe checkout URL';
			wc_get_logger()->error( 'Could not create a Bitcoin invoice for order ' . $order->get_id() . ': ' . $detail, array( 'source' => 'ebp-bitcoin' ) );
			wc_add_notice( __( 'Bitcoin payment is not available right now. Please choose another method or try again shortly.', 'ebp-bitcoin' ), 'error' );
			return array( 'result' => 'failure' );
		}

		$order->update_meta_data( '_ebp_invoice_id', (string) $invoice['id'] );
		$order->update_meta_data( '_ebp_checkout_url', (string) $invoice['checkout_url'] );
		$order->update_status( 'on-hold', __( 'Waiting for the Bitcoin payment.', 'ebp-bitcoin' ) );
		if ( ! $existing ) {
			wc_reduce_stock_levels( $order->get_id() );
		}
		$order->save();
		if ( function_exists( 'WC' ) && WC()->cart && ( ! function_exists( 'is_wc_endpoint_url' ) || ! is_wc_endpoint_url( 'order-pay' ) ) ) {
			WC()->cart->empty_cart();
		}

		return array(
			'result'   => 'success',
			'redirect' => (string) $invoice['checkout_url'],
		);
	}

	/** Customers who return to an unpaid order get a link back to the payment page. */
	public function maybe_show_pay_link( $order_id ) {
		$order = wc_get_order( $order_id );
		if ( ! $order || $order->get_payment_method() !== $this->id || $order->is_paid() ) {
			return;
		}
		$url = $order->get_meta( '_ebp_checkout_url' );
		$inv = $order->get_meta( '_ebp_invoice_id' );
		if ( $url && $order->has_status( 'on-hold' ) && EBP_Core::is_safe_checkout_url( $url, $this->get_option( 'server_url' ), $inv ) ) {
			echo '<p><a class="button" href="' . esc_url( $url ) . '">' . esc_html__( 'Pay with Bitcoin', 'ebp-bitcoin' ) . '</a></p>';
		}
	}

	/** One line in WooCommerce -> Status -> Logs (source: ebp-bitcoin). Never contains keys or secrets. */
	private function log( $level, $message ) {
		wc_get_logger()->log( $level, $message, array( 'source' => 'ebp-bitcoin' ) );
	}

	private function reply( $code, $message ) {
		status_header( $code );
		header( 'Content-Type: application/json; charset=utf-8' );
		echo wp_json_encode( array( 'message' => $message ) );
		exit;
	}

	/** Called by the payment server: verify, re-check with the server, update the order. */
	public function handle_webhook() {
		$content_length = isset( $_SERVER['CONTENT_LENGTH'] ) ? $_SERVER['CONTENT_LENGTH'] : null;
		$body           = EBP_Core::read_bounded_body( 'php://input', $content_length );
		if ( false === $body ) {
			$this->log( 'warning', 'Payment notice refused: request body exceeded the 64 KiB size limit.' );
			$this->reply( 413, 'payload too large' );
		}
		$header = isset( $_SERVER['HTTP_X_EBP_SIGNATURE'] ) ? sanitize_text_field( wp_unslash( $_SERVER['HTTP_X_EBP_SIGNATURE'] ) ) : '';

		if ( ! EBP_Core::verify_signature( $this->get_option( 'webhook_secret' ), $header, $body, time() ) ) {
			$this->log( 'warning', 'Payment notice refused: its signature did not match the Signing secret saved here.' );
			$this->reply( 401, 'bad signature' );
		}
		$event = json_decode( $body, true );
		if ( ! is_array( $event ) || empty( $event['invoice_id'] ) || ! is_scalar( $event['invoice_id'] ) ) {
			// Signed but not about an invoice (for example the dashboard's test message).
			$this->reply( 200, 'ok' );
		}
		$invoice_id = trim( (string) $event['invoice_id'] );
		if ( '' === $invoice_id ) {
			$this->reply( 200, 'ok' );
		}

		// Source of truth: ask the server BEFORE loading/locking the order.
		$invoice = $this->client()->get_invoice( $invoice_id );
		if ( is_wp_error( $invoice ) ) {
			$this->log( 'warning', 'Payment notice for invoice ' . $invoice_id . ': could not confirm with the payment server (' . $invoice->get_error_message() . ').' );
			$this->reply( 503, 'could not confirm with the payment server' );
		}

		// Resolve directly from the server's signed order reference (avoids a slow
		// full-table meta scan on _ebp_invoice_id). The lock callback below verifies
		// the order's payment method and reference match before applying anything.
		$order_id = EBP_Core::order_id_from_ref( isset( $invoice['order_id'] ) ? $invoice['order_id'] : '' );
		if ( $order_id <= 0 ) {
			$this->log( 'warning', 'Payment notice for invoice ' . $invoice_id . ' ignored: no order here has that invoice.' );
			$this->reply( 200, 'unknown invoice' );
		}

		$outcome = $this->with_order_lock(
			$order_id,
			function () use ( $order_id, $invoice_id, $invoice ) {
				$order = wc_get_order( $order_id );
				if ( ! ( $order instanceof WC_Order ) || $this->id !== $order->get_payment_method() ) {
					return array( 'ignored' => 'unknown invoice' );
				}
				if ( EBP_Core::order_id_from_ref( isset( $invoice['order_id'] ) ? $invoice['order_id'] : '' ) !== $order->get_id() ) {
					return array(
						'ignored' => 'invoice does not belong to this order',
						'ref'     => isset( $invoice['order_id'] ) ? (string) $invoice['order_id'] : '',
					);
				}
				$current_invoice_id = (string) $order->get_meta( '_ebp_invoice_id' );
				if ( '' !== $current_invoice_id && $current_invoice_id !== $invoice_id ) {
					$this->log( 'info', 'Payment notice for an earlier invoice (' . $invoice_id . ') of order ' . $order->get_id() . '.' );
				}
				$status = $this->apply_invoice( $order, $invoice_id, $invoice );
				return array(
					'status'       => $status,
					'order_status' => $order->get_status(),
				);
			}
		);

		if ( ! empty( $outcome['ignored'] ) ) {
			if ( 'unknown invoice' === $outcome['ignored'] ) {
				$this->log( 'warning', 'Payment notice for invoice ' . $invoice_id . ' ignored: no matching Bitcoin order found.' );
			} else {
				$this->log( 'warning', 'Payment notice for order ' . $order_id . ' ignored: the invoice belongs to order reference "' . ( isset( $outcome['ref'] ) ? $outcome['ref'] : '' ) . '".' );
			}
			$this->reply( 200, $outcome['ignored'] );
		}

		$this->log( 'info', 'Payment notice handled: order ' . $order_id . ', server says "' . $outcome['status'] . '", order is now "' . $outcome['order_status'] . '".' );
		$this->reply( 200, 'ok' );
	}

	/**
	 * Bring an order in line with what the payment server says about its invoice.
	 * Safe to call more than once: every branch checks the order first. Returns
	 * the invoice status the server reported.
	 */
	private function apply_invoice( $order, $invoice_id, $invoice ) {
		$status = isset( $invoice['status'] ) ? (string) $invoice['status'] : '';
		$sats   = isset( $invoice['paid_sats'] ) ? (int) $invoice['paid_sats'] : 0;
		$total  = isset( $invoice['amount_sats'] ) ? (int) $invoice['amount_sats'] : 0;

		switch ( EBP_Core::action_for_status( $status ) ) {
			case 'paid':
				// Never resurrect an order that was already marked paid once and then
				// manually cancelled or refunded by the shop owner.
				$already_paid_once = ( method_exists( $order, 'get_date_paid' ) && ! empty( $order->get_date_paid() ) )
					|| '' !== (string) $order->get_meta( '_ebp_paid_applied' );
				if ( $already_paid_once ) {
					break;
				}
				if ( ! $order->is_paid() && ! EBP_Core::amounts_match(
					isset( $invoice['fiat_currency'] ) ? $invoice['fiat_currency'] : '',
					isset( $invoice['fiat_amount'] ) ? $invoice['fiat_amount'] : '',
					$order->get_currency(),
					$order->get_total(),
					$this->order_decimals( $order )
				) ) {
					if ( (string) $order->get_meta( '_ebp_mismatch_invoice' ) !== $invoice_id ) {
						$order->update_meta_data( '_ebp_mismatch_invoice', $invoice_id );
						$order->save();
						$order->add_order_note( __( 'A Bitcoin payment arrived, but the order total no longer matches the invoice it was made for. The order was NOT marked paid. Check the amount in your wallet and complete or refund it by hand.', 'ebp-bitcoin' ) );
					}
				} elseif ( ! $order->is_paid() ) {
					if ( $order->has_status( array( 'cancelled', 'failed', 'refunded' ) ) ) {
						$order->add_order_note( __( 'Bitcoin payment arrived after this order was cancelled. Check stock before shipping.', 'ebp-bitcoin' ) );
					}
					$order->update_meta_data( '_ebp_paid_applied', $invoice_id );
					$order->add_order_note( sprintf(
						/* translators: 1: sats received, 2: sats expected */
						__( 'Bitcoin payment received (%1$d of %2$d sats).', 'ebp-bitcoin' ),
						$sats,
						$total
					) );
					$order->payment_complete( $invoice_id );
				}
				break;
			case 'underpaid':
				if ( (string) $sats !== (string) $order->get_meta( '_ebp_underpaid_sats' ) ) {
					$order->update_meta_data( '_ebp_underpaid_sats', (string) $sats );
					$order->save();
					$order->add_order_note( sprintf(
						/* translators: 1: sats received so far, 2: sats expected */
						__( 'Partial Bitcoin payment received (%1$d of %2$d sats). Waiting for the rest.', 'ebp-bitcoin' ),
						$sats,
						$total
					) );
				}
				break;
			case 'expired':
				// Only cancel when this is still the order's current active invoice
				// (a superseded earlier invoice expiring must never cancel an active order).
				if ( $order->has_status( 'on-hold' ) && (string) $order->get_meta( '_ebp_invoice_id' ) === (string) $invoice_id ) {
					$order->update_status( 'cancelled', __( 'The Bitcoin payment window ended without a full payment.', 'ebp-bitcoin' ) );
				}
				break;
		}
		return $status;
	}

	/**
	 * Hourly safety net (called from EBP_Watch): ask the payment server about an
	 * order that is still On hold, so a payment whose notice never arrived still
	 * completes the order. Uses the same server check as a notice. Returns false
	 * when the server could not be asked, so the caller can stop for this hour.
	 */
	public function check_with_server( $order ) {
		$invoice_id = (string) $order->get_meta( '_ebp_invoice_id' );
		if ( '' === $invoice_id ) {
			return true;
		}
		$invoice = $this->client()->get_invoice( $invoice_id );
		if ( is_wp_error( $invoice ) ) {
			$data = $invoice->get_error_data();
			$code = is_array( $data ) && isset( $data['status'] ) ? (int) $data['status'] : 0;
			if ( 401 === $code || 403 === $code || 429 === $code ) {
				// About the connection, not this order (wrong API key, a blocked
				// address, too many requests): stop for this hour; every order is
				// asked again next hour.
				$this->log( 'warning', 'Hourly check: the payment server refused the request (HTTP ' . $code . ': ' . $invoice->get_error_message() . '). Check the API key in the plugin settings. Trying again next hour.' );
				return false;
			}
			if ( $code >= 400 && $code < 500 ) {
				// The server answered, about this one order (for example an invoice
				// it no longer has): skip it this hour, and keep checking the others.
				$this->log( 'warning', 'Hourly check for order ' . $order->get_id() . ': the payment server does not know invoice ' . $invoice_id . ' (' . $invoice->get_error_message() . ').' );
				return true;
			}
			$this->log( 'warning', 'Hourly check for order ' . $order->get_id() . ': could not reach the payment server (' . $invoice->get_error_message() . ').' );
			return false;
		}
		$order_id = $order->get_id();
		if ( EBP_Core::order_id_from_ref( isset( $invoice['order_id'] ) ? $invoice['order_id'] : '' ) !== $order_id ) {
			return true;
		}
		$this->with_order_lock(
			$order_id,
			function () use ( $order, $order_id, $invoice_id, $invoice ) {
				$fresh = function_exists( 'wc_get_order' ) ? wc_get_order( $order_id ) : $order;
				if ( ! $fresh ) {
					return;
				}
				if ( method_exists( $fresh, 'get_payment_method' ) && $this->id !== $fresh->get_payment_method() ) {
					return;
				}
				$before = $fresh->get_status();
				$status = $this->apply_invoice( $fresh, $invoice_id, $invoice );
				if ( $fresh->get_status() !== $before ) {
					$fresh->add_order_note( __( 'Found by the hourly check: the notice from your payment server about this order had not arrived. Check the notification address on your payment server (Connect tab, card 3).', 'ebp-bitcoin' ) );
					$this->log( 'info', 'Hourly check: order ' . $fresh->get_id() . ', server says "' . $status . '", order is now "' . $fresh->get_status() . '" (its notice had not arrived).' );
				}
			}
		);
		return true;
	}
}

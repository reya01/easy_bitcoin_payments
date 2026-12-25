<?php
// Plain-PHP test of the hourly check's answer to server errors, with small
// stand-ins for WordPress, WooCommerce and the server client.
// Run: php hourly-check-test.php
define( 'ABSPATH', __DIR__ );
define( 'EBP_TESTING', true );

$logged = array();
function __( $s ) {
	return $s;
}
class WC_Payment_Gateway {
	public function get_option( $k ) {
		return 'api_key' === $k ? 'k' : 'https://pay.example.com';
	}
}
class WP_Error {
	private $data;
	public function __construct( $code, $msg, $data ) {
		$this->data = $data;
	}
	public function get_error_data() {
		return $this->data;
	}
	public function get_error_message() {
		return 'refused';
	}
}
function is_wp_error( $x ) {
	return $x instanceof WP_Error;
}
class Logger {
	public function log( $level, $message ) {
		global $logged;
		$logged[] = $message;
	}
}
function wc_get_logger() {
	return new Logger();
}
class EBP_Client {
	public static $status  = 0;
	public static $invoice = null;
	public function get_invoice( $id ) {
		if ( null !== self::$invoice ) {
			return self::$invoice;
		}
		return new WP_Error( 'http', 'refused', array( 'status' => self::$status ) );
	}
}
function wc_get_price_decimals() {
	return 2;
}
class Order {
	public $status       = 'on-hold';
	public $date_paid    = null;
	public $meta         = array( '_ebp_invoice_id' => 'inv_1' );
	public $notes        = array();
	public $completed    = 0;
	public function get_meta( $k ) {
		return isset( $this->meta[ $k ] ) ? $this->meta[ $k ] : '';
	}
	public function update_meta_data( $k, $v ) {
		$this->meta[ $k ] = $v;
	}
	public function save() {}
	public function get_id() {
		return 7;
	}
	public function get_status() {
		return $this->status;
	}
	public function get_currency() {
		return 'USD';
	}
	public function get_total() {
		return '10.00';
	}
	public function is_paid() {
		return in_array( $this->status, array( 'processing', 'completed' ), true );
	}
	public function get_date_paid() {
		return $this->date_paid;
	}
	public function has_status( $s ) {
		return is_array( $s ) ? in_array( $this->status, $s, true ) : $this->status === $s;
	}
	public function add_order_note( $n ) {
		$this->notes[] = $n;
	}
	public function payment_complete( $tx = '' ) {
		$this->completed++;
		$this->status    = 'processing';
		$this->date_paid = '2026-12-24T00:00:00Z';
	}
	public function update_status( $s, $note = '' ) {
		$this->status = $s;
		if ( '' !== $note ) {
			$this->notes[] = $note;
		}
	}
}
require __DIR__ . '/../ebp-bitcoin/includes/class-ebp-core.php';
require __DIR__ . '/../ebp-bitcoin/includes/class-ebp-gateway.php';

$fail = 0;
function check( $name, $ok ) {
	global $fail;
	echo ( $ok ? 'PASS  ' : 'FAIL  ' ) . $name . "\n";
	if ( ! $ok ) {
		$fail++;
	}
}

$gateway = ( new ReflectionClass( 'EBP_Gateway' ) )->newInstanceWithoutConstructor();
$answer  = function ( $status ) use ( $gateway ) {
	global $logged;
	$logged              = array();
	EBP_Client::$invoice = null;
	EBP_Client::$status  = $status;
	return $gateway->check_with_server( new Order() );
};

foreach ( array( 401, 403, 429 ) as $code ) {
	check( "HTTP $code stops the hourly check (asked again next hour)", false === $answer( $code ) );
	check( "HTTP $code is logged as a connection problem, not an unknown invoice", 1 === count( $logged ) && false !== strpos( $logged[0], 'API key' ) && false === strpos( $logged[0], 'does not know' ) );
}
check( 'HTTP 404 skips only this order', true === $answer( 404 ) );
check( 'HTTP 404 says the server does not know the invoice', false !== strpos( $logged[0], 'does not know invoice inv_1' ) );
check( 'HTTP 400 skips only this order', true === $answer( 400 ) );
check( 'no answer stops the hourly check', false === $answer( 0 ) );
check( 'a server error stops the hourly check', false === $answer( 502 ) );

// M3 regression: manually cancelled or refunded previously paid order must NEVER be resurrected.
EBP_Client::$invoice = array(
	'order_id'      => 'wc-7',
	'status'        => 'paid',
	'paid_sats'     => 10000,
	'amount_sats'   => 10000,
	'fiat_currency' => 'USD',
	'fiat_amount'   => '10.00',
);
$paid_then_cancelled = new Order();
$gateway->check_with_server( $paid_then_cancelled );
check( 'first paid check completes order and records _ebp_paid_applied', 1 === $paid_then_cancelled->completed && 'inv_1' === $paid_then_cancelled->get_meta( '_ebp_paid_applied' ) );

$paid_then_cancelled->status = 'cancelled';
$gateway->check_with_server( $paid_then_cancelled );
check( 'manually cancelled previously paid order stays cancelled on recheck', 'cancelled' === $paid_then_cancelled->status && 1 === $paid_then_cancelled->completed );

$paid_then_refunded            = new Order();
$paid_then_refunded->status    = 'refunded';
$paid_then_refunded->date_paid = '2026-12-23T12:00:00Z';
$gateway->check_with_server( $paid_then_refunded );
check( 'refunded order with date_paid stays refunded on recheck', 'refunded' === $paid_then_refunded->status && 0 === $paid_then_refunded->completed );

$unpaid_expired         = new Order();
$unpaid_expired->status = 'cancelled';
$gateway->check_with_server( $unpaid_expired );
check( 'unpaid expired order still revives when late payment arrives', 'processing' === $unpaid_expired->status && 1 === $unpaid_expired->completed );

// H24 regression: expiry of a superseded earlier invoice must NEVER cancel an active on-hold order.
$apply = new ReflectionMethod( 'EBP_Gateway', 'apply_invoice' );
$apply->setAccessible( true );
$active_order       = new Order();
$active_order->meta = array( '_ebp_invoice_id' => 'inv_2' );
$apply->invoke(
	$gateway,
	$active_order,
	'inv_1',
	array(
		'order_id' => 'wc-7',
		'status'   => 'expired',
	)
);
check( 'expired superseded invoice does not cancel active on-hold order', 'on-hold' === $active_order->status );
$apply->invoke(
	$gateway,
	$active_order,
	'inv_2',
	array(
		'order_id' => 'wc-7',
		'status'   => 'expired',
	)
);
check( 'expired current active invoice cancels on-hold order', 'cancelled' === $active_order->status );

exit( $fail ? 1 : 0 );

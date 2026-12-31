<?php
/**
 * Plugin Name:       Easy Bitcoin Payments for WooCommerce
 * Description:       Accept Bitcoin in WooCommerce through your own Easy Bitcoin Payments server.
 * Version:           0.4.0-rc1
 * Requires at least: 6.8
 * Requires PHP:      8.1
 * License:           MIT
 * Text Domain:       ebp-bitcoin
 * Domain Path:       /languages
 * WC requires at least: 10.6
 *
 * @package EBP_Bitcoin
 */

if ( ! defined( 'ABSPATH' ) ) {
	exit;
}

define( 'EBP_BITCOIN_VERSION', '0.4.0-rc1' );
define( 'EBP_BITCOIN_FILE', __FILE__ );

add_action(
	'plugins_loaded',
	function () {
		load_plugin_textdomain( 'ebp-bitcoin', false, dirname( plugin_basename( EBP_BITCOIN_FILE ) ) . '/languages' );
	},
	5
);

add_action(
	'before_woocommerce_init',
	function () {
		if ( class_exists( \Automattic\WooCommerce\Utilities\FeaturesUtil::class ) ) {
			\Automattic\WooCommerce\Utilities\FeaturesUtil::declare_compatibility( 'custom_order_tables', __FILE__, true );
			\Automattic\WooCommerce\Utilities\FeaturesUtil::declare_compatibility( 'cart_checkout_blocks', __FILE__, true );
		}
	}
);

add_action(
	'plugins_loaded',
	function () {
		if ( ! class_exists( 'WC_Payment_Gateway' ) ) {
			return;
		}
		require_once __DIR__ . '/includes/class-ebp-core.php';
		require_once __DIR__ . '/includes/class-ebp-client.php';
		require_once __DIR__ . '/includes/class-ebp-gateway.php';
		require_once __DIR__ . '/includes/class-ebp-watch.php';
		EBP_Watch::init();

		add_filter(
			'woocommerce_payment_gateways',
			function ( $gateways ) {
				$gateways[] = 'EBP_Gateway';
				return $gateways;
			}
		);
		$get_gateway = function () {
			if ( function_exists( 'WC' ) && WC()->payment_gateways() ) {
				$gateways = WC()->payment_gateways()->payment_gateways();
				if ( isset( $gateways['ebp_bitcoin'] ) && $gateways['ebp_bitcoin'] instanceof EBP_Gateway ) {
					return $gateways['ebp_bitcoin'];
				}
			}
			return new EBP_Gateway();
		};
		add_action(
			'woocommerce_thankyou_ebp_bitcoin',
			function ( $order_id ) use ( $get_gateway ) {
				$get_gateway()->maybe_show_pay_link( $order_id );
			}
		);
		add_action(
			'woocommerce_view_order',
			function ( $order_id ) use ( $get_gateway ) {
				$get_gateway()->maybe_show_pay_link( $order_id );
			}
		);
	},
	11
);

add_action(
	'woocommerce_blocks_loaded',
	function () {
		if ( ! class_exists( 'Automattic\WooCommerce\Blocks\Payments\Integrations\AbstractPaymentMethodType' ) ) {
			return;
		}
		require_once __DIR__ . '/includes/class-ebp-blocks.php';
		add_action(
			'woocommerce_blocks_payment_method_type_registration',
			function ( $registry ) {
				$registry->register( new EBP_Blocks() );
			}
		);
	}
);

register_deactivation_hook(
	__FILE__,
	function () {
		require_once __DIR__ . '/includes/class-ebp-watch.php';
		EBP_Watch::deactivate();
	}
);

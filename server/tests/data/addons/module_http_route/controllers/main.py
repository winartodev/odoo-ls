from odoo import http
from odoo.http import route as odoo_route

PATH_CONSTANT = '/my/constant'


class OrdersController(http.Controller):

    @http.route('/my/orders', auth='user', type='http', methods=['GET'])
    def orders(self):
        return 'orders'

    @http.route(['/my/multi', '/my/multi/<int:record_id>', PATH_CONSTANT, 42], auth='public')
    def multi(self, record_id=None):
        return 'multi'

    @odoo_route('/my/aliased', auth='none')
    def aliased(self):
        return 'aliased'

    @http.route(route='/my/keyword', auth='public')
    def keyword(self):
        return 'keyword'

    @http.route(f'/my/{PATH_CONSTANT}')
    def not_literal(self):
        return 'f-string'

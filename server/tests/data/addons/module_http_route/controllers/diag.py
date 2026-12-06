from odoo import http


class DiagController(http.Controller):

    @http.route('/d/lower', methods=['get'], auth='user', type='http')
    def lower(self):
        return 1

    @http.route('/d/bad-method', methods=['FOO', 'POST'])
    def bad_method(self):
        return 1

    @http.route('/d/bad-type', type='soap')
    def bad_type(self):
        return 1

    @http.route('/d/bad-auth', auth='nobody')
    def bad_auth(self):
        return 1

    @http.route('/d/custom-auth', auth='custom')
    def custom_auth(self):
        return 1

    @http.route('/d/json', type='json')
    def deprecated_json(self):
        return 1

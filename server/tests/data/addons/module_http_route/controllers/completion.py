from odoo import http


class CompletionController(http.Controller):

    @http.route('/c/auth', auth='')
    def complete_auth(self):
        return 1

    @http.route('/c/type', type='')
    def complete_type(self):
        return 1

    @http.route('/c/methods', methods=[''])
    def complete_methods(self):
        return 1

    @http.route('/c/methods/lower', methods=['po'])
    def complete_methods_lower(self):
        return 1

    @http.route('/c/keyword', au)
    def complete_keyword(self):
        return 1

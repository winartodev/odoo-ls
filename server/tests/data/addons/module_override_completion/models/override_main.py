from odoo import models


class OverrideBaseMain(models.Model):
    _inherit = 'override.base'

    def shared_name(self, main_arg, extra=None):
        return super().shared_name(main_arg)

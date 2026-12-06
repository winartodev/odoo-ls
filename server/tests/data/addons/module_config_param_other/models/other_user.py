from odoo import models


class ConfigParamOtherUser(models.Model):
    _name = 'config.param.other.user'
    _description = 'Config parameter users in an unrelated module'

    def use_params(self):
        icp = self.env['ir.config_parameter'].sudo()
        return icp.get_param('cp.')

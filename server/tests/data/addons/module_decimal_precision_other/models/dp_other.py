from odoo import fields, models


class DpOutside(models.Model):
    _name = 'dp.outside'
    _description = 'Decimal precision outside of the dependencies'

    price = fields.Float(digits='DP Alpha')
    price_own = fields.Float(digits='DP Outside')
    price_partial = fields.Float(digits='DP ')
